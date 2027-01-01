# Finestra Windows di Unhoard — piano di implementazione

- **Obiettivo** — Portare Unhoard dal terminale alla finestra Windows in cinque tappe. La prima permette di scegliere un volume o una cartella, analizzarli e consultare Cartelle in sola lettura.
- **Architettura** — `unhoard-core` conserva l'albero e i contratti del motore. Il nuovo `unhoard-app` gestisce stato, righe, ordinamento, ricerca, formati e testi. `unhoard-win` implementa `Host` e il nuovo `unhoard-ui` gestisce disegno, tastiera, mouse e accessibilità. La CLI e la finestra riusano la logica comune.
- **Stack** — Rust 2024, Win32, DirectWrite e GDI per il disegno software, Windows UI Automation, `windows` e `windows-sys` nelle versioni già usate nel workspace, Cargo e Nextest per le verifiche.
- **Spec** — [Documento di progetto](../superpowers/specs/2026-12-27-unhoard-design.md), sezione 11 per la finestra e sezione 6 per i crate. Il piano CLI di riferimento è [quello archiviato](archivio/command-line-plan.md). Per le basi grafiche vale `RustTaskManager/docs/ui-design.md`.

- **Per chi esegue** — Un task alla volta con la skill superpowers:subagent-driven-development. Le caselle si spuntano solo a passo verificato.

## Vincoli globali

- Un task per ramo e PR verso `initial-development`, sul checkout ordinario. Ogni PR compila e passa i controlli del workspace da sola, una volta integrate quelle che la precedono.
- `unhoard-app` dipende dal motore portabile e la CI lo compila e lo prova anche su macOS. La dipendenza Windows va da `unhoard-win` a `unhoard-app`. I test della logica comune usano un `Host` finto.
- Nella prima tappa `Host` copre soltanto volumi, stato dei privilegi, apertura e scansione, aggiornamento, salvataggio, rappresentazione dei percorsi e conversione delle date locali. Ogni tappa successiva aggiunge le operazioni che usa.
- Un solo thread di lavoro possiede l'albero. Il thread della finestra invia comandi e riceve piccole istantanee possedute delle righe visibili. Ogni risposta, compresi avanzamento e avvisi, porta la sessione. Le risposte delle sessioni superate vengono scartate.
- Comandi, risposte e stato esposti alla grafica sono valori posseduti con record, enum, interi, stringhe e collezioni di questi tipi. I contratti Rust del worker possono usare riferimenti al motore. UniFFI resta fuori da queste tappe.
- La CLI conserva testi, JSON `format: 1` e codici `0`, `1`, `2`, `3`, `4`. Si spostano gli ausili senza stato nella tappa 1, la rimozione nella 2, i suggerimenti nella 3 e i duplicati nella 4. I test esistenti della CLI restano parte del controllo di ogni estrazione.
- L'eseguibile è `unhoard-ui.exe`, accanto a `unhoard.exe`. Supporto a Windows 10 1809 e successivi, Windows 11, x64 e ARM64. RustTaskManager resta intatto e la copia conserva le attribuzioni applicabili.
- I nomi e i percorsi presentati all'utente, anche nei tooltip e nei nomi accessibili, rendono visibili i caratteri di controllo e di cambio di direzione con le stesse regole della CLI.
- Test grafici fuori schermo, alberi sintetici e cartelle temporanee preparate per la prova. I dischi virtuali sono riservati ai job GitHub. Nel repository pubblico entrano soltanto esempi fittizi, conteggi e misure anonime, senza dati personali, percorsi reali o nomi di modelli.
- Ogni tappa termina con una prova dell'utente. Programmi e compressione sul posto seguono la quinta tappa. La scheda Programmi compare soltanto quando quella funzione è disponibile.

## Punti da non dimenticare

- Nome con `U+202E`, controllo o surrogato spaiato — `disk_names_are_spelled_without_invisible_controls`, task 1.1.
- Volume locale scollegato o sostituito dietro la stessa lettera — `a_replaced_drive_is_not_the_chosen_volume`, task 1.3.
- Scansione annullata che consegna un risultato dopo la scelta di un altro disco — `a_late_scan_cannot_replace_the_new_session`, task 1.6.
- Aggiornamento che assegna a un'altra cartella lo slot della riga corrente — `refresh_restores_paths_and_rejects_reused_slots`, task 1.6.
- Cartella con 300.000 figli e scorrimento in fondo — `a_wide_folder_pages_without_resorting_or_walking_the_prefix`, task 1.5.

## Fase 1 — Volumi, scansione e Cartelle in sola lettura

### Task 1.1 — Crate comune e formati condivisi con la CLI

- **Crea** `crates/unhoard-app/{Cargo.toml,src/lib.rs,src/display.rs,tests/display.rs}` e `.github/workflows/app-macos.yml`.
- **Modifica** `Cargo.toml`, `Cargo.lock`, `crates/unhoard/Cargo.toml`, `crates/unhoard/src/show.rs` e `crates/unhoard/src/cli/scan.rs`.
- **Prova** `crates/unhoard-app/tests/display.rs`, i test esistenti di `show.rs` e `cli/scan.rs` e `crates/unhoard/tests/cli.rs`.
- **Usa** le firme esistenti `show::printable(text: &str) -> String`, `show::size(bytes: u64) -> String`, `show::text(name: &[u8]) -> String` e `cli::scan::unattributed(used: u64, allocated: u64) -> i128`, queste ultime due private.
- **Produce** nel nuovo `unhoard_app::display` `pub fn printable(text: &str) -> String`, `pub fn spell_name(name: &[u8]) -> String`, `pub fn display_name(name: &[u8]) -> String`, `pub fn size(bytes: u64) -> String` e `pub fn unattributed(used: u64, allocated: u64) -> i128`.

- [x] **Passo 1:** Scrivere `disk_names_are_spelled_without_invisible_controls`. `display_name(b"a\x1b\xe2\x80\xaetxt\xed\xa0\x80")` vale `"a<U+001B><U+202E>txt<U+D800>"`, `spell_name` sullo stesso input conserva `U+001B` e `U+202E`, `size(1536)` vale `"1.5 KiB"` e `unattributed(1000, 4096)` vale `-3096`. Il test usa le nuove esportazioni, ancora assenti.
- [x] **Passo 2:** Implementare le cinque firme in `display.rs` spostando il codice della CLI e i suoi ausili privati. `display_name` combina la decodifica con la resa sicura. In `show.rs` delegare alle funzioni comuni, conservando il confine tra testo da mostrare e stringhe JSON. In `cli/scan.rs` importare `unattributed` e lasciare lì `largest`, che serve al riepilogo globale della CLI.
- [x] **Passo 3:** Aggiungere il job macOS per modifiche a `unhoard-app`, `unhoard-core` o alla configurazione Cargo condivisa. `cargo check -p unhoard-app` e `cargo test -p unhoard-app` passano su macOS. `cargo nextest run -p unhoard-app -p unhoard` passa sul runner Windows con gli stessi test della CLI.
- [x] **Passo 4:** Commit `Extract shared display helpers into unhoard-app`.

### Task 1.2 — Contratto dei formati locali e catalogo

- **Crea** `crates/unhoard-app/{src/host.rs,src/text.rs,tests/text.rs}` e `crates/unhoard-win/src/display.rs`.
- **Modifica** i `lib.rs` dei due crate, `crates/unhoard-win/Cargo.toml`, `Cargo.lock` e `crates/unhoard/src/show.rs`.
- **Prova** `crates/unhoard-app/tests/text.rs`, i test di `crates/unhoard-win/src/display.rs` e i test della CLI sui percorsi e sulle date.
- **Usa** `show::joined<'a>(names: impl IntoIterator<Item = &'a [u8]>) -> String`, `show::date(unix_seconds: i64) -> String` e `unhoard_win::locate::loses_a_name(typed: &Path) -> bool`.
- **Produce** il nuovo `pub trait Host: Send + 'static` con `fn display_path(&self, parts: &[Vec<u8>]) -> String` e `fn local_date(&self, unix_seconds: i64) -> Option<LocalDateTime>`.
- **Produce** `unhoard_app::text::{pub fn text(locale: Locale, key: TextKey) -> String, pub fn format_date(locale: Locale, local: Option<LocalDateTime>) -> String}` e `unhoard_win::display::{pub struct WinHost, pub fn joined<N: AsRef<[u8]>>(names: impl IntoIterator<Item = N>) -> String, pub fn disk(path: &Path) -> String, pub fn local_date(unix_seconds: i64) -> Option<LocalDateTime>}`.
- **Decisioni** — `Locale` ha `It` ed `En`. `LocalDateTime` contiene `year: u16` e `month`, `day`, `hour`, `minute` come `u8`. Le parti di percorso restano byte del motore fino alla conversione. Le etichette nuove si aggiungono al catalogo bilingue nel task che le introduce.

- [x] **Passo 1:** Scrivere `dates_and_labels_follow_the_window_language`. Con `2026-12-29 19:35` il formato vale `"29/12/2026 19:35"` in italiano e `"2026-12-29 19:35"` in inglese. `None` vale `"—"` in entrambe le lingue e `TextKey::Folders` vale `"Cartelle"` e `"Folders"`. Il nuovo catalogo e i formati ancora mancano.
- [x] **Passo 2:** Implementare `text` e `format_date` in `text.rs`. Spostare in `unhoard-win/src/display.rs` la giunzione Windows, la scelta della forma verbatim e la conversione locale con l'ora legale della data richiesta. Spostare lì anche le prove con fusi deterministici. Delegare da `show.rs`, mantenendo `"-"` per la data CLI mancante e la resa attuale dei percorsi JSON.
- [x] **Passo 3:** Eseguire `cargo nextest run -p unhoard-app -p unhoard-win -p unhoard` in CI Windows. Risultato atteso: verde, inclusi i casi UNC, punto finale, campo data e surrogati. Su macOS deve passare `cargo test -p unhoard-app`.
- [x] **Passo 4:** Commit `Share Windows path and date conversion`.

### Task 1.3 — Volumi, scelta del percorso e prima scansione

- **Crea** `crates/unhoard-win/src/app_host.rs` e `crates/unhoard-win/tests/app_host.rs`.
- **Modifica** `crates/unhoard-app/src/host.rs` e `crates/unhoard-win/src/lib.rs`.
- **Prova** `crates/unhoard-win/tests/app_host.rs` con volumi simulati, una cartella temporanea e un archivio di scansioni temporaneo.
- **Usa** `volume::survey_volumes() -> VolumeSurvey`, `volume::is_elevated() -> bool`, `volume::volume_of(path: &Path) -> Result<Volume, ScanError>`, `volume::used_space(volume: &Volume) -> u64`, `scanner::method_for(target: &Target, elevated: bool) -> Method` e `walk::absolute(path: &Path) -> io::Result<PathBuf>`.
- **Usa** `store::open_unsaved(target: &Target, store: Option<&Store>, force_full: bool, progress: &Progress, on_fallback: impl Fn(&ScanError) + Send + Sync + 'static) -> Result<Opened, ScanError>` e `store::Store::save(&self, tree: &Tree, meta: &SnapshotMeta) -> io::Result<()>`.
- **Produce** su `WinHost`, spostato da `display.rs` in `app_host.rs`, `pub fn new() -> Self`, `pub fn with_store(store: Option<Store>) -> Self` e l'implementazione di `Host`. Estende il contratto con `fn volumes(&mut self) -> VolumeListing`, `fn is_elevated(&self) -> bool`, `fn open_scan(&mut self, target: &ScanTarget, signals: ScanSignals) -> Result<OpenedScan, HostError>` e `fn save_scan(&mut self, scan: &OpenedScan) -> Result<(), HostError>`.
- **Decisioni** — Nuovi tipi `VolumeListing`, `VolumeInfo`, `VolumeKey`, `ScanTarget`, `OpenedScan`, `ScanSignals` e `HostError`. `VolumeInfo` ha chiave opaca, radice e etichetta da mostrare, file system, tipo, totale e libero. L'elenco include anche le unità saltate e il motivo. `ScanTarget` è `Volume { key: VolumeKey }` o `Folder { path: Vec<u8> }`, con byte consegnati dal selettore della piattaforma. `OpenedScan` contiene `ScanOutcome`, motivo di scansione completa, byte usati se disponibili e `save_due`. Rimane nel worker.
- **Decisioni** — `ScanSignals` contiene il `Progress` condiviso e il canale interno per il motivo del ripiego. Il modello riceve cause tipizzate, con eventuali dettagli già resi visibili. I volumi di rete e rimovibili partono soltanto dopo una scelta esplicita, come quelli interni.

- [x] **Passo 1:** Scrivere `a_replaced_drive_is_not_the_chosen_volume`. La scelta di `T:\` con seriale `17` seguita da una rilettura con seriale `18` restituisce `HostError::VolumeChanged`, con `0` aperture del motore e `0` scritture. Un `T:\` scomparso restituisce `HostError::NotFound`. Scrivere `a_folder_walk_is_read_only`: due file temporanei producono `Method::Walk`, `files == 2`, `save_due == false` e archivio assente.
- [x] **Passo 2:** Implementare il contratto in `host.rs` e `app_host.rs`. Tenere la corrispondenza tra le chiavi e i volumi enumerati nel worker e riverificare il volume locale alla scelta, usando il suo identificatore di montaggio quando disponibile. Con un’identità locale diversa chiedere una nuova scelta. Per `Folder` verificare il percorso assoluto e trattarlo come cartella, anche su NTFS. Mostrare il metodo effettivo, i non leggibili e l'eventuale ripiego. Aprire senza salvare, applicare `save_due` e usare `Store::for_user()` nel costruttore di produzione.
- [x] **Passo 3:** Eseguire `cargo test -p unhoard-win --test app_host`. Risultato atteso: entrambi i test passano, i file temporanei restano intatti e il test usa soltanto lo store esplicitamente iniettato.
- [x] **Passo 4:** Commit `Adapt Windows volume selection and scans to Host`.

### Task 1.4 — Aggiornamento dell'albero vivo

- **Crea** `crates/unhoard-win/src/store/tests.rs` per esercitare la decisione di aggiornamento con uno `Scanner` finto.
- **Modifica** `crates/unhoard-app/src/host.rs`, `crates/unhoard-win/src/{app_host,store}.rs` e `crates/unhoard-win/tests/app_host.rs`.
- **Prova** i test nuovi dello store e dell'adattatore, più `crates/unhoard-win/tests/store.rs`.
- **Usa** `Scanner::refresh(&self, tree: &mut Tree, meta: &mut SnapshotMeta, progress: &Progress) -> Result<Refresh, ScanError>`, `NtfsScanner::new(volume: &Volume) -> Self` e `Tree::skipped(&self) -> u64`.
- **Produce** `Host::refresh_scan(&mut self, target: &ScanTarget, scan: &mut OpenedScan, signals: ScanSignals) -> Result<(), HostError>` e la nuova funzione interna `store::refresh_loaded(scanner: &dyn Scanner, opened: &mut Opened, progress: &Progress) -> Result<Refresh, ScanError>`.
- **Decisioni** — `save_scan` riceve `&mut OpenedScan` e azzera `save_due` a scrittura riuscita. `OpenedScan::outcome` è `None` se un errore arriva dopo aver scartato o modificato l'albero: così non si può mostrare né salvare. Una scansione per cartelle tiene invece il vecchio albero finché il nuovo è pronto. Un volume rimasto lo stesso conserva la sua chiave quando si rilegge l'elenco.
- **Decisioni** — L'aggiornamento NTFS usa albero e cursore vivi. Per una scansione per cartelle si ripete la scansione. Se serve un albero completo, si conserva il motivo restituito dal motore. Lo spazio usato si riferisce al volume intero.

- [x] **Passo 1:** Scrivere `a_live_refresh_uses_the_cursor_and_keeps_unsaved_work`: su `1000` nodi, `11` modifiche danno `Updated { changed: 11 }` e `save_due == true`; un secondo aggiornamento di `0` modifiche prima del salvataggio lascia `save_due == true`. Scrivere `lost_history_is_shown_after_a_full_scan`: `FullScanNeeded(HistoryLost)` fa partire una sola scansione completa, mostra `HistoryLost` e pubblica il nuovo totale di `8192` byte.
- [x] **Passo 2:** Implementare `refresh_loaded` nello store e `refresh_scan` nell'adattatore. Condividere con la riapertura dello store il calcolo della scadenza e della quota di modifiche, conservando la data dell'ultimo salvataggio. Riconvalidare l'identità locale prima di aggiornare. Propagare annullamento e volume scomparso. In caso di scansione completa, liberare il vecchio albero prima di costruire il nuovo quando il motore ha già dichiarato inutilizzabile quello vivo.
- [x] **Passo 3:** Eseguire `cargo test -p unhoard-win --lib store` e `cargo test -p unhoard-win --test store --test app_host`. Risultato atteso: aggiornamenti e riaperture esistenti verdi, con il motivo completo preservato nel nuovo adattatore.
- [x] **Passo 4:** Commit `Refresh the live scan through the Windows store`.

### Task 1.5 — Proiezione indicizzata delle righe Cartelle

- **Crea** `crates/unhoard-app/src/rows.rs` e `crates/unhoard-app/tests/rows.rs`.
- **Modifica** `crates/unhoard-app/src/{lib,text}.rs`.
- **Prova** `crates/unhoard-app/tests/rows.rs` con alberi costruiti in memoria e contatori di visite e ordinamenti.
- **Usa** `Tree::children(&self, id: NodeId) -> impl Iterator<Item = NodeId> + '_`, `Tree::totals(&self, id: NodeId) -> Totals`, `Tree::own(&self, id: NodeId) -> Own`, `Tree::parent(&self, id: NodeId) -> Option<NodeId>` e `Tree::name(&self, id: NodeId) -> &[u8]`.
- **Produce** `pub fn share_of(part: u64, total: u64) -> Option<u16>` e, sul nuovo `FolderRows` interno, `pub(crate) fn new(generation: u64, sort: SortOrder) -> Self`, `pub(crate) fn set_open(&mut self, tree: &Tree, row: RowKey, open: bool) -> bool`, `pub(crate) fn set_sort(&mut self, tree: &Tree, sort: SortOrder)` e `pub(crate) fn page(&self, tree: &Tree, request: Viewport, host: &dyn Host, locale: Locale) -> Page`.
- **Produce** `RowKey { generation: u64, slot: u32 }`, `Viewport { first: u64, limit: u16 }`, `Page { generation: u64, revision: u64, first: u64, total: u64, rows: Vec<Row> }` e i nuovi `Row`, `SortColumn`, `SortOrder`. `RowKey` è opaca per la finestra. `Row` porta profondità, espandibilità, apertura, dati e celle formattate.
- **Decisioni** — Radice implicita aperta. Colonne Nome, Spazio su disco, % del totale, File e Modificato. Dimensione logica aggiungibile. Ordine iniziale per byte allocati decrescenti, con spareggio sul nome in byte e poi sullo slot. Le cartelle usano il totale e la data più recente del ramo. `i64::MIN` indica data assente. La quota è in centesimi di punto percentuale, con `u128` per il calcolo e valore assente se il totale vale zero. Dopo la prova dell'utente la quota è sul totale analizzato, uguale per tutte le righe, e ordina come lo spazio su disco.
- **Decisioni** — Per ogni cartella aperta almeno una volta conservare il vettore ordinato dei figli e l'indice inverso per slot. Una riapertura riusa l'ordine della generazione. Cambiare colonna o verso ricostruisce l'ordine dei soli rami aperti e invalida quello dei rami chiusi.
- **Decisioni** — In ogni ramo aperto un indice bilanciato, per posizione tra fratelli, conserva somme di prefisso dei discendenti visibili dei soli figli espansi. Per raggiungere un rango si cerca tra i fratelli usando quelle somme, poi si scende nei rami aperti. Si prosegue da lì per la sola pagina, al massimo 256 righe. Le aperture aggiornano soltanto gli indici degli antenati. Righe formattate e nomi copiati restano limitati alla pagina.

- [x] **Passo 1:** Scrivere `a_wide_folder_pages_without_resorting_or_walking_the_prefix`: una cartella `wide` con `300_000` figli di `1` byte con nomi da `f000000` a `f299999` produce `300_001` righe visibili. Con `first = 299_997`, `limit = 4` la pagina va da `f299996` a `f299999`. Su `1_000` pagine di `64` righe si formattano esattamente `64_000` righe, si visitano meno di `160_000` posizioni complessive e il contatore di ordinamenti dei figli di `wide` resta `1` anche dopo chiusura e riapertura. Scrivere `shares_and_sizes_are_made_from_allocated_bytes`: `4096/16384` vale `Some(2500)`, `0/0` vale `None` e `u64::MAX/u64::MAX` vale `Some(10000)`.
- [x] **Passo 2:** Implementare le firme in `rows.rs`, con contatori disponibili ai test, ordinamento pigro, indice di rango, scorrimento a interi e formattazione della sola pagina. Una richiesta oltre la fine restituisce zero righe mantenendo il totale.
- [x] **Passo 3:** Eseguire `cargo test -p unhoard-app --test rows --release`. Risultato atteso: contatori nei limiti su Windows e macOS, ordine ripetibile e zero pagine oltre 256 righe. Le soglie in millisecondi si misurano nel task 1.13.
- [x] **Passo 4:** Commit `Project folder rows lazily by viewport`.

### Task 1.6 — Worker, avanzamento e generazioni

- **Crea** `crates/unhoard-app/src/{worker,session}.rs`, `crates/unhoard-app/tests/worker.rs` e `crates/unhoard-app/tests/support/mod.rs`.
- **Modifica** `crates/unhoard-app/src/{lib,host,rows,text}.rs`.
- **Prova** `crates/unhoard-app/tests/worker.rs` con un `Host` finto e barriere controllate dal test.
- **Usa** `Tree::path(&self, id: NodeId) -> Vec<&[u8]>`, `Tree::apply(&mut self, changes: &[Change])`, `Progress::items(&self) -> u64`, `Progress::bytes_done(&self) -> u64`, `Progress::bytes_total(&self) -> u64` e `Progress::cancel(&self)`.
- **Produce** `pub fn start_worker(host: Box<dyn Host>, locale: Locale) -> std::io::Result<WindowApp>` per l'avvio Rust. La facciata espone `WindowApp::submit(&mut self, command: Command) -> Submit`, `WindowApp::try_event(&mut self) -> Option<Envelope>` e `WindowApp::view(&self) -> ViewState`.
- **Produce** `FolderRows::remember(&self, tree: &Tree) -> FolderMemory` e `FolderRows::restore(&mut self, tree: &Tree, memory: FolderMemory)` all'interno di `unhoard-app`.
- **Decisioni** — `Command` copre elenco volumi, apertura, aggiornamento, annullamento, `Viewport`, apertura e chiusura di ramo, ordinamento e riga corrente. `Envelope { session: u64, event: Event }` marca ogni risposta. Le pagine portano anche la sequenza della richiesta. `ViewState` contiene fase, metodo, motivi e avvisi, ultima pagina e riga corrente, conteggi ed eventuale avanzamento.
- **Decisioni** — L'apertura di un'altra origine o l'aggiornamento sostituisce la sessione. Un aggiornamento costruisce comunque una nuova generazione, anche con zero modifiche. Le modifiche di proiezione nella stessa generazione cambiano la revisione. Il worker valida sessione e chiave e la facciata scarta pagine superate.
- **Decisioni** — Coda di azioni limitata, ultimo viewport sostituibile, annullamento atomico fuori coda. Sul thread grafico gli invii e la ricezione sono tentativi immediati. In caso di coda piena si riprova al prossimo risveglio conservando l'ordine delle azioni. L'avanzamento è campionato al massimo ogni 100 ms e usa i byte soltanto se il totale è noto. La chiusura chiede lo stop e svincola la finestra dall'attesa del worker.
- **Decisioni** — Prima della mutazione salvare i cammini byte per byte dei rami aperti e della riga corrente. Dopo, risolverli sotto la stessa radice, raggruppando le risoluzioni per padre per leggere ciascun elenco una volta. Si ripristina il cammino esatto o, per la riga corrente sparita, l'antenato presente più vicino. La radice implicita dà il ripiego alla prima riga. Si eliminano gli indici della vecchia generazione.

- [x] **Passo 1:** Scrivere `a_late_scan_cannot_replace_the_new_session`: la risposta di A in sessione `1` arriva dopo aver scelto B in sessione `2`. Su B restano `2` righe e il totale `8192`, con `0` eventi di A accettati. Scrivere `refresh_restores_paths_and_rejects_reused_slots`: `/keep` resta aperta, `/gone` sparisce, `/new` riusa lo slot di `/gone` ma resta chiusa, la riga corrente torna a `/keep` se era `/keep/gone`, e una chiave della generazione `7` è respinta nella `8`.
- [x] **Passo 2:** Scrivere `a_failed_save_leaves_the_first_page_available`. Durante un salvataggio bloccato dal simulatore si riceve già una pagina di `2` righe e si possono accodare comandi. Al rilascio, `HostError::SaveFailed` produce `1` avviso, conserva le `2` righe e ammette il prossimo aggiornamento.
- [x] **Passo 3:** Implementare la facciata in `session.rs`, il lavoro seriale in `worker.rs` e il ripristino in `rows.rs`. Pubblicare la prima pagina prima del salvataggio, iniziare la scrittura quando le richieste interattive già pendenti sono servite e riportarne l'esito con la sessione originale. Durante una scrittura già iniziata la finestra mantiene l'ultima pagina disponibile e indica il lavoro in corso. Su errore di aggiornamento l'eventuale pagina conservata appare come precedente, con le azioni sulle righe sospese fino a un risultato valido.
- [x] **Passo 4:** Eseguire `cargo test -p unhoard-app --test worker`. Risultato atteso: test verdi senza ritardi temporizzati, ripristino a partire dai byte del percorso e risposte tardive prive di effetti sulla vista.
- [x] **Passo 5:** Commit `Run window scans in a session-scoped worker`.

### Task 1.7 — Ricerca per nome in Cartelle

- **Crea** `crates/unhoard-app/src/search.rs` e `crates/unhoard-app/tests/search.rs`.
- **Modifica** `crates/unhoard-app/src/{lib,rows,session,worker,text}.rs`.
- **Prova** la ricerca sintetica e la sostituzione di query tramite la facciata.
- **Usa** `Tree::id_limit(&self) -> usize`, `Tree::contains(&self, id: NodeId) -> bool` e `display::display_name(name: &[u8]) -> String`.
- **Produce** la nuova variante `Command::Search { query: String }` e le firme interne `Search::new(generation: u64, query: String) -> Self` e `Search::advance(&mut self, tree: &Tree, budget: u32) -> SearchState`.
- **Decisioni** — Sottostringa sul nome visualizzato, con confronto senza distinzione di maiuscole Unicode. Ricerca piatta, con il cammino nel tooltip della riga. Massimo `10_000` corrispondenze conservate e indicazione di limite raggiunto. La ricerca procede in lotti da `4096` slot, lasciando passare i comandi tra lotti. La vista normale conserva aperture, ordinamento e riga corrente quando si svuota il campo.

- [x] **Passo 1:** Scrivere `a_new_query_discards_the_old_batch`: `"caffè"` trova `"CAFFÈ.txt"` e `"caffè.png"` ma esclude `"caffe.txt"`. Dopo aver ricevuto il primo lotto e sostituito la query con `"png"`, il risultato finale è una riga, `"caffè.png"`, e `0` pagine della vecchia revisione sono accettate. Con `10_001` corrispondenze si conservano `10_000` chiavi e si mostra il limite.
- [x] **Passo 2:** Implementare `Search` in `search.rs` e collegare comando, paginazione e ripristino in `worker.rs`. Una nuova query, un cambio di sessione o la ripartenza su un albero aggiornato invalidano il lavoro di ricerca precedente.
- [x] **Passo 3:** Eseguire `cargo test -p unhoard-app --test search --test worker`. Risultato atteso: pagine della ricerca limitate come Cartelle e al più `4096` slot esaminati tra due occasioni di servire comandi.
- [x] **Passo 4:** Commit `Search folder names in bounded worker batches`.

### Task 1.8 — Eseguibile Win32 e basi grafiche

- **Crea** `crates/unhoard-ui/{Cargo.toml,build.rs,src/lib.rs,src/main.rs,src/window.rs,src/gfx.rs,src/gfx/glass.rs,src/metrics.rs,src/theme.rs}`. Aggiunge `crates/unhoard-ui/THIRD_PARTY_NOTICES.md` per la provenienza delle parti copiate.
- **Modifica** `Cargo.lock`. **Prova** i test raster interni in `crates/unhoard-ui/src/gfx.rs` e l'ispezione del manifest dell'eseguibile.
- **Usa** da RustTaskManager `Graphics::new(window: HWND, size: (u32, u32), dpi: Dpi) -> windows_core::Result<Self>`, `Graphics::resize(&mut self, size: (u32, u32), dpi: Dpi) -> windows_core::Result<()>` e `Dpi::new(value: u32) -> Self`. Per `Graphics` l'`HWND` è quello del crate `windows`.
- **Produce** le nuove firme `pub fn run() -> std::io::Result<()>`, `fn main() -> std::process::ExitCode` e `Graphics::present(&self, target: windows_sys::Win32::Graphics::Gdi::HDC, damaged: PixelRect) -> windows_core::Result<()>` nella copia adattata del renderer.
- **Copia ora** da `crates/rtm-ui/src/` `metrics.rs` per DIP e metriche, `theme.rs` per palette, contrasto e accento, `gfx.rs` per DirectWrite e DIB, e `gfx/glass.rs` per il vetro software. Da `gfx.rs` esclude il tipo icona di RTM e il recupero del dispositivo grafico. Da `theme.rs` esclude le variabili RTM e conserva il controllo della build per i menu scuri dal 1903.
- **Copia ora** da `crates/rtm-ui/src/window.rs` le parti HWND, STA, DPI e ciclo dei messaggi. Esclude campionatore, tray, azioni sui processi e modalità di avvio RTM. Scrive `lib.rs` e `main.rs` di Unhoard. Da `crates/rtm/build.rs` riprende il manifest Per-Monitor V2, Common Controls v6, `asInvoker` e percorsi lunghi. Esclude `crates/rtm/resources.rc`, `crates/rtm/assets/rtm.ico` e `xtask/src/icon.rs`.
- **Copia nei task seguenti** `background.rs` per i risvegli, `chrome.rs` per barra e capsula, `grid.rs` per il viewport, `table.rs` per le interazioni, `menus.rs` per i popup, `tooltip.rs` per i tooltip, `uia/mod.rs` e `uia/providers.rs` per il ponte COM, `uia/variant.rs` per i valori COM.
- **Usa come riferimento** `app.rs`, `actions_ui.rs`, `commands.rs`, `requests.rs`, `format.rs`, `strings.rs`, `settings.rs`, `uia/tree.rs`, `view_model.rs`, `integration/mod.rs`, `integration/single_instance.rs`, `views.rs`, `views/processes.rs` e `views/settings.rs`. Formati, catalogo, stato e proiezioni di Unhoard provengono dai suoi crate.
- **Lascia fuori** `app/etw.rs`, `app/handles.rs`, `app/startup.rs`, `app_phase4.rs`, `app_phase5a.rs`, `details_model.rs`, `details_pane.rs`, `diagnosis_text.rs`, `etw_host.rs`, `export_ui.rs`, `history.rs`, `install_banner.rs`, `palette.rs`, `rules_ui.rs`, `services_model.rs`, `startup_impact.rs`, `users.rs`, `vt_ui.rs`, `vt_worker.rs` e `who.rs`.
- **Lascia fuori** `integration/about.rs`, `integration/args.rs`, `integration/autostart.rs`, `integration/compact.rs`, `integration/explorer.rs`, `integration/ifeo.rs`, `integration/install.rs`, `integration/launch.rs`, `integration/run_task.rs`, `integration/self_update.rs`, `integration/tray.rs`, `views/diagnosis.rs`, `views/performance.rs`, `views/services.rs` e `views/startup.rs`.
- **Lascia fuori** `strings/de.rs`, `strings/es.rs`, `strings/fr.rs`, `strings/ja.rs`, `strings/ko.rs`, `strings/pt_br.rs`, `strings/ru.rs` e `strings/zh_hans.rs`.

- [x] **Passo 1:** Scrivere `retained_paint_replays_the_damaged_pixels`: con DIB da `16 × 16`, un rettangolo di danno da `(2, 3)` a `(5, 7)` ricopia `12` pixel e lascia gli altri a `0x00112233`. A `144` DPI, `Dpi::pixels(24.0)` vale `36`. Verificare su superfici in memoria, con il nuovo percorso di presentazione ancora assente.
- [x] **Passo 2:** Implementare `run` in `window.rs`, `main` in `main.rs` e `present` in `gfx.rs`. Comporre un fotogramma trattenuto nel DIB e ridisegnare la regione danneggiata anche se lo stato è pulito. Mostrare subito l'interfaccia vuota, usare `BeginPaint` e `EndPaint` e ricreare la superficie dopo errore. Preservare stride, orientamento, ritaglio del testo e ordine del vetro. Applicare rettangolo e nuove metriche con `WM_DPICHANGED`.
- [x] **Passo 3:** Eseguire `cargo test -p unhoard-ui --lib` e `cargo build --release -p unhoard-ui`. Risultato atteso: test fuori schermo verdi ed eseguibile GUI con manifest `asInvoker` e Per-Monitor V2.
- [x] **Passo 4:** Commit `Add the native Windows rendering shell`.

### Task 1.9 — Collegare volumi, Cartelle e aggiornamento alla finestra

- **Crea** `crates/unhoard-ui/src/{background,chrome,grid}.rs` e `crates/unhoard-ui/tests/window_model.rs`.
- **Modifica** `crates/unhoard-ui/{Cargo.toml,src/lib.rs,src/window.rs}`, `crates/unhoard-app/src/text.rs` e `Cargo.lock`.
- **Prova** `crates/unhoard-ui/tests/window_model.rs` con pagine possedute e un host finto, senza sessione desktop.
- **Usa** `unhoard_app::start_worker(host: Box<dyn Host>, locale: Locale) -> std::io::Result<WindowApp>`, `WindowApp::try_event(&mut self) -> Option<Envelope>` e `WinHost::new() -> Self`, prodotti nella fase corrente.
- **Produce** `pub fn run_window(host: Box<dyn Host>, locale: Locale) -> std::io::Result<()>`, `pub fn viewport_for(first: u64, body_px: u32, dpi: u32) -> Viewport` e `pub fn on_refresh_trigger(state: RefreshState, trigger: RefreshTrigger) -> RefreshDecision`.
- **Copia** `background.rs` per il risveglio senza payload, `chrome.rs` per barra, stato e capsula, `grid.rs` per geometria e disegno del viewport. Esclude i job RTM, le sue schede e i suoi totali, e sostituisce l'offset verticale assoluto in `f32` con un rango intero.
- **Decisioni** — La barra mostra volume, scelta cartella, Cartelle, ricerca e Aggiorna. Lo stato mostra metodo, non leggibili, ultima analisi e, per il volume intero, spazio usato e `Spazio non attribuito` con il segno. Durante la scansione iniziale appare l'avanzamento. La ricerca segue la lingua UI di Windows, italiano per il LANGID primario italiano e inglese negli altri casi.
- **Decisioni** — F5 aggiorna l'origine corrente. Il ritorno da un'altra finestra aggiorna un volume con risultato valido. Durante una scansione si accorpa al più un F5 pendente, mentre l'attivazione si assorbe nel lavoro corrente. Il ritorno dal selettore o da un popup della stessa finestra è un evento interno.

- [x] **Passo 1:** Scrivere `focus_and_f5_coalesce_without_reopening_a_dialog`: da stato pronto, un F5 invia `1` aggiornamento e tre attivazioni mentre è in corso ne inviano `0` altri. Il ritorno dal selettore genera `0` richieste. Scrivere `a_large_scroll_position_keeps_its_last_row`: `viewport_for(299_997, 144, 144)` vale `Viewport { first: 299_997, limit: 4 }`.
- [x] **Passo 2:** Implementare `run_window` e `on_refresh_trigger` in `window.rs` e `viewport_for` in `grid.rs`. Consegnare risvegli con `WM_APP` senza puntatori al risultato, consumare gli eventi a lotti e ridisegnare sulle modifiche visibili. Far dipendere ogni richiesta di pagina dalla geometria corrente. Usare il tema e le metriche anche per la schermata vuota e i messaggi di errore.
- [x] **Passo 3:** Eseguire `cargo test -p unhoard-ui --test window_model` e `cargo build -p unhoard-ui`. Risultato atteso: verde, con il viewport esatto a grandi offset e una sola richiesta di aggiornamento per il caso provato.
- [x] **Passo 4:** Commit `Connect the Windows scan and folder views`.

### Task 1.10 — Tastiera, selettore cartella e azioni di consultazione

- **Crea** `crates/unhoard-ui/src/{input,menus,tooltip}.rs`, `crates/unhoard-win/src/shell.rs` e `crates/unhoard-ui/tests/input.rs`.
- **Modifica** `crates/unhoard-ui/src/{lib,window,grid}.rs`, `crates/unhoard-win/src/lib.rs` e `crates/unhoard-app/src/{session,worker,text}.rs`.
- **Prova** input e menu con eventi simulati e il percorso Windows con vettori fittizi, senza aprire Esplora file o gli Appunti dei test locali.
- **Usa** `Tree::path(&self, id: NodeId) -> Vec<&[u8]>` e `unhoard_win::act::disk_path<N: AsRef<[u8]>>(names: &[N]) -> PathBuf`.
- **Produce** `pub fn key_intent(key: Key, state: InputState) -> Option<InputIntent>`, `pub fn choose_folder(owner: HWND) -> std::io::Result<Option<Vec<u8>>>` e `pub fn open_in_explorer(parts: &[Vec<u8>], folder: bool) -> std::io::Result<()>`. Il selettore usa l'`HWND` di `windows-sys`.
- **Produce** `Command::RowPath { row: RowKey, action: PathAction }` e `Event::RowPath { row: RowKey, parts: Vec<Vec<u8>>, folder: bool, action: PathAction }`. Il worker genera il percorso soltanto per una riga valida. `PathAction` ha `Copy` e `OpenInExplorer`.
- **Copia** da `table.rs` la gestione di input e intestazioni, da `menus.rs` il contenitore Win32 del menu e da `tooltip.rs` ritardo e a capo. Esclude selezione di processi, formati e comandi RTM. Nel menu di Cartelle entrano `Apri in Esplora file` e `Copia percorso`.
- **Decisioni** — Tab attraversa i controlli. Su/Giù, Pagina Su/Giù, Inizio/Fine muovono la riga corrente. Sinistra chiude un ramo o va al padre, Destra apre o va al primo figlio. Doppio clic sulla cartella apre il ramo. `Ctrl+F` mette a fuoco la ricerca, `Esc` la svuota, `Shift+F10` apre il menu. Riga corrente e selezione per liberare spazio sono stati distinti.

- [x] **Passo 1:** Scrivere `keyboard_and_mouse_share_the_folder_intents`: Destra sulla cartella chiusa alla riga `12` produce una sola apertura, Sinistra sulla figlia alla riga `13` torna alla `12`, `Shift+F10` propone esattamente `[OpenInExplorer, Copy]`. Una risposta di percorso con generazione precedente produce `0` chiamate al sistema.
- [x] **Passo 2:** Implementare `key_intent` in `input.rs`, il selettore nativo e `open_in_explorer` in `unhoard-win/src/shell.rs`. Il selettore modale parte dopo aver rilasciato il prestito allo stato della finestra. Esplora file riceve una cartella da aprire o un file da evidenziare, tramite la shell su un thread di servizio. Gli Appunti ricevono UTF-16 dal percorso esatto dietro il comando esplicito, mentre menu, errori e tooltip usano la resa sicura.
- [x] **Passo 3:** Eseguire `cargo test -p unhoard-ui --test input` e `cargo test -p unhoard-win --lib`. Risultato atteso: verde, compreso il caso fittizio di un nome con punto finale e surrogato spaiato, ricostruito senza perdita per il trasporto Windows.
- [x] **Passo 4:** Commit `Add folder navigation and read-only shell commands`.

### Task 1.11 — Richiesta dei diritti di amministratore

- **Crea** `crates/unhoard-win/src/elevation.rs` e `crates/unhoard-ui/tests/elevation.rs`.
- **Modifica** `crates/unhoard-win/src/lib.rs`, `crates/unhoard-ui/src/{main,lib,window}.rs` e `crates/unhoard-app/src/text.rs`.
- **Prova** il flusso con un avviatore finto. La richiesta UAC reale è riservata alla prova dell'utente.
- **Usa** `unhoard_win::volume::is_elevated() -> bool` e `Host::is_elevated(&self) -> bool`. Da `RustTaskManager/crates/rtm-ui/src/actions_ui.rs` e `integration/single_instance.rs` riprende il protocollo di passaggio come riferimento.
- **Produce** `pub fn restart_elevated(args: RestartArgs) -> Result<RestartResult, RestartError>` in `unhoard-win` e `pub fn elevation_intent(state: ElevationState, input: ElevationInput) -> ElevationIntent` nella finestra.
- **Decisioni** — Avvio con `asInvoker`. Come da sezione 7 della specifica, la finestra chiede subito a Windows di riavviarsi come amministratore, una sola volta per avvio. Se l'utente rifiuta, il processo aperto continua con la scansione per cartelle e un pulsante permette di riprovare. Resta sempre un solo processo. L'opzione per non chiedere all'avvio arriva con le impostazioni, nella tappa 5. Il passaggio usa un mutex di sessione per utente, una classe di finestra propria e l'argomento `--restarted-from <pid>`: il nuovo processo non chiede più i diritti da solo, ignora la finestra del vecchio e aspetta che il mutex si liberi. Una seconda apertura porta in primo piano la finestra che c'è, anche se elevata. Dopo 8 secondi senza risposta la finestra si apre comunque: un altro programma non deve mai impedire l'avvio. Il riavvio porta alla scelta del disco.

- [x] **Passo 1:** Scrivere `elevation_is_asked_once_at_start_and_a_refusal_keeps_the_window`: l'avvio senza privilegi invoca il simulatore `1` volta e quello già elevato `0`, la prima scansione dopo un rifiuto `0` volte, due pressioni del pulsante mentre una richiesta è pendente producono `1` invocazione, l'annullamento UAC produce `0` chiusure e la scansione per cartelle resta disponibile. Un passaggio riuscito produce `1` chiusura. Un argomento malformato è ignorato.
- [x] **Passo 2:** Implementare `restart_elevated` in `elevation.rs` con `ShellExecuteExW` e `runas` su un thread di servizio. Collegare `elevation_intent` in `window.rs`, il passaggio all'avvio e il testo `Riavvia come amministratore` / `Restart as administrator` nel catalogo. Chiudere la vecchia finestra quando Windows ha avviato la nuova e usare il risultato annullato per riabilitare il pulsante.
- [x] **Passo 3:** Eseguire `cargo test -p unhoard-ui --test elevation` e `cargo build --release -p unhoard-ui`. Risultato atteso: verde, senza richieste UAC nei test automatici.
- [x] **Passo 4:** Commit `Ask for administrator rights at start`.

### Task 1.12 — Accessibilità della finestra e di Cartelle

- **Crea** `crates/unhoard-ui/src/uia/{mod,providers,tree,variant}.rs` e `crates/unhoard-ui/tests/accessibility.rs`.
- **Modifica** `crates/unhoard-ui/src/{lib,window,chrome,grid}.rs` e `crates/unhoard-app/src/text.rs`.
- **Prova** la proiezione UIA fuori schermo e i provider con una pagina sintetica. La prova tramite Narratore si svolge con l'utente.
- **Usa** `WindowApp::view(&self) -> ViewState`, `WindowApp::submit(&mut self, command: Command) -> Submit` e `viewport_for(first: u64, body_px: u32, dpi: u32) -> Viewport`.
- **Produce** `pub fn accessibility_snapshot(view: ViewState, layout: AccessLayout) -> AccessSnapshot` e `pub fn accessibility_intent(snapshot: &AccessSnapshot, action: AccessAction) -> Option<InputIntent>`.
- **Copia** `uia/mod.rs` per ciclo di vita, coda azioni ed eventi, `uia/providers.rs` per radice e frammenti COM, `uia/variant.rs` per `VARIANT` e `SAFEARRAY`. Scrive `uia/tree.rs` per Unhoard. Esclude l'elenco completo di riepiloghi RTM, gli identificatori di processo e i rami riservati alle sue schede.
- **Decisioni** — Il provider espone nomi, ruoli, intestazioni, livello, stato espanso, riga corrente e posizione logica nel totale. Le righe fuori schermo si raggiungono con lo scorrimento accessibile o con i comandi da tastiera, richiedendo il nuovo viewport. Il campo nativo conserva il proprio provider. Gli eventi di avanzamento vengono accorpati. Il provider tratta gli identificatori delle righe vecchie come scaduti e invia le azioni allo stesso percorso dell'input.

- [x] **Passo 1:** Scrivere `accessibility_exposes_only_the_viewport_and_can_scroll_to_the_end`: su `300_001` righe totali con `24` visibili il provider costruisce `24` frammenti di riga. Lo scorrimento al `100%` chiede `first == 299_977`. Il nome accessibile `a<U+202E>b` contiene `0` caratteri `U+202E` letterali. Un'azione su una riga della generazione precedente produce `None`.
- [x] **Passo 2:** Implementare `accessibility_snapshot` in `uia/tree.rs`, `accessibility_intent` nel ponte e `WM_GETOBJECT` in `window.rs`. Usare i limiti in pixel dello schermo, invocare i comandi tramite coda e pubblicare gli eventi dopo avere aggiornato il modello visibile. Al `WM_NCDESTROY` scollegare il provider e azzerare i dati HWND.
- [x] **Passo 3:** Eseguire `cargo test -p unhoard-ui --test accessibility`. Risultato atteso: verde, con costo di ricostruzione e differenze proporzionale alla pagina visibile.
- [x] **Passo 4:** Commit `Expose window and folder navigation to UI Automation`.

### Task 1.13 — Misure, compatibilità e prima prova con l'utente

- **Crea** `crates/unhoard-ui/tests/scroll_scale.rs`, `crates/unhoard-ui/examples/window_fixture.rs` e `docs/window-verification.md`.
- **Modifica** `.github/workflows/virtual-disk.yml`, `crates/unhoard-win/tests/virtual_disk.rs` e `README.md`.
- **Prova** Windows x64, build ARM64, suite macOS del crate comune e dischi virtuali GitHub. La verifica visuale della build su Windows 10 1809 usa soltanto il simulatore o una cartella creata per la prova.
- **Usa** `unhoard_ui::run_window(host: Box<dyn Host>, locale: Locale) -> std::io::Result<()>`, `WinHost::with_store(store: Option<Store>) -> Self` e `TreeBuilder::new(root_file_id: u64, root_name: &[u8]) -> Self`.
- **Produce** nel nuovo esempio `fn fixture_host() -> Box<dyn Host>` e nel test `fn measure_scroll(samples: u32) -> ScrollMetrics`. `ScrollMetrics` registra separatamente tempo di elaborazione della pagina, tempo del fotogramma e ordinamenti osservati.
- **Decisioni** — Per `1_000` richieste da `64` righe su `300_000` fratelli già ordinati, misurare dalla richiesta alla pagina utilizzabile e dall'inizio del disegno alla fine della composizione fuori schermo. Su build release, a `144` DPI, obiettivi al 95º percentile rispettivamente `8 ms` e `16,7 ms` sul banco dichiarato. Misurare a parte la prima pagina, che comprende il primo ordinamento. Il tempo del fotogramma si misura con una prova dentro il crate, accanto a `pictures`. In CI le soglie ripetibili sono i contatori del task 1.5.
- **Decisioni** — Il test GitHub Windows dell'adattatore opera sul volume provvisorio con un suo store. La prova di sistema esercita NTFS con e senza privilegi e scansione per cartelle su exFAT e ReFS. I job esistenti continuano a coprire FAT32 e i casi del motore già in matrice.

- [x] **Passo 1:** Scrivere `scrolling_at_scale_builds_only_the_requested_pages`: dopo il primo viewport, `1_000` richieste producono `1_000` pagine, al massimo `64` righe per pagina, `0` ordinamenti aggiuntivi e `0` chiamate disco. Scrivere `window_host_refresh_matches_a_full_scan` sul disco virtuale NTFS: due file sintetici sotto la cartella campione diventano tre dopo una modifica, ed elenco e totale allocato del campione coincidono con una scansione completa.
- [x] **Passo 2:** Implementare `fixture_host` e `measure_scroll`. Registrare scenario, versione Windows, DPI e percentili in `docs/window-verification.md`. Aggiungere il test dell'adattatore alla matrice NTFS esistente e documentare nel README l'avvio della finestra.
- [x] **Passo 3:** Eseguire `cargo test -p unhoard-ui --test scroll_scale --release`, `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings` e `cargo nextest run --workspace --profile ci`. Attendere macOS e i workflow `virtual-disk.yml` con `only=scan` e `release-check.yml` sul ramo della PR. Risultato atteso: tutti verdi, test NTFS eseguito e binario ARM64 prodotto.
- [x] **Passo 4:** Commit `Verify Windows folder browsing and scroll performance`.
- [x] **Passo 5:** Far provare all'utente `cargo run --release -p unhoard-ui --example window_fixture` e l'eseguibile con una cartella temporanea dedicata. Provare cambio origine durante la scansione, F5, salto all'ultima riga, ricerca, tastiera e Narratore, contrasto elevato, tema chiaro e scuro, passaggio al `150%` DPI e annullamento UAC. Registrare l'esito senza percorsi e chiudere la tappa dopo il riscontro.

## Fase 2 — Selezione, Rivedi e libera, Cestino e zip

- **Obiettivo** — Caselle in Cartelle, conteggio della selezione, elenco completo di revisione, conferma, avanzamento, annullamento e risultato. Distinguere lo spazio nel Cestino dallo spazio liberato e aggiornare la vista dopo l'operazione. Comprende `Libera subito lo spazio` e l'eliminazione definitiva di ciò che il Cestino non accetta, ciascuna con la sua seconda conferma (sezione 8 della specifica).
- **Dalla CLI** — Spostare da `cli/remove.rs` e `cli/remove/{engine,scanned,zip,report}.rs` gli stati di revisione ed esecuzione, le stime e gli esiti strutturati. La CLI continua a gestire dialoghi testuali, argomenti, JSON e codici di uscita.
- **Manca al motore della finestra** — Selezione incrementale con stato misto e deduplicazione tra genitori e figli, istantanea posseduta di revisione e gestione della sua scadenza. Riusare protezioni, verifica immediata dell'identità, Cestino, verifica zip e registro già presenti.
- **Rischi principali** — File in uso, quota o Cestino disattivato, doppio conteggio, spazio libero insufficiente, modifica degli originali e annullamento tra scrittura e verifica.

- [x] **Passo 1:** Mostrare all'utente il dettaglio di questa tappa e avere il suo consenso.

### Decisioni della tappa

- **Una selezione per scansione.** Cartelle e ricerca condividono le caselle. F5 e il cambio di origine azzerano la selezione all'avvio e la barra lo dice. Finché c'è una selezione, una revisione o un esito aperto, l'aggiornamento automatico al ritorno sulla finestra non parte: chi va a controllare un file in Esplora file ritrova le sue spunte. Se l'aggiornamento fallisce e conserva le righe, queste restano consultabili con le azioni sospese fino a una scansione riuscita. Il riavvio come amministratore riparte dalla scelta del disco, con zero elementi selezionati.
- **Una casella per elemento da trattare.** Selezionare una cartella copre tutto il ramo e assorbe le selezioni interne. La casella di un figlio coperto è spenta: un clic o Spazio non cambiano nulla e mostrano «Incluso in Bozze. Togli la spunta a Bozze per scegliere le singole voci». Lo stato misto indica che sono selezionate solo alcune voci sotto la cartella.
- **Un'azione per revisione.** `Rivedi e libera` apre sul Cestino. `Crea zip verificati` prepara una revisione per la stessa selezione e indica le voci escluse. Questa scelta riusa il percorso dei due comandi CLI e rende esplicito il destino di ciascun elemento.
- **Una conferma per ogni passaggio.** La prima conferma autorizza il piano mostrato. Le due eventuali conferme definitive valgono ciascuna per il proprio elenco e per l'operazione corrente. Il fuoco iniziale e il pulsante predefinito sono sempre quelli che riportano indietro o lasciano gli elementi dove sono.
- **Tre cifre con significati distinti.** La selezione mostra lo spazio allocato nella scansione e la quota sull'intera origine analizzata. Il risultato distingue i byte stimati nel Cestino, quelli stimati liberati con l'eliminazione e la dimensione degli zip scritti.
- **Un solo percorso Rust per CLI e finestra.** `unhoard-app` governa revisione, esecuzione ed esiti. `unhoard-win` parla con il sistema attraverso le protezioni e il registro esistenti. Il worker possiede host, albero e righe. La finestra disegna istantanee e invia comandi senza attendere il worker.

### Schermate

**Cartelle e risultati della ricerca**

```text
[V: Paper Moons ▾]  Cartelle   [Cerca per nome             ]  [Aggiorna]
    Nome                         Spazio su disco   % del totale
[−] ▾ Progetti
[x]     ▸ Bozze                          8 MiB           8,00%
[ ]     ▸ Da tenere
[x] ▸ Modelli                            4 MiB           4,00%

2 elementi selezionati · 12 MiB su 100 MiB analizzati (12,00%)
[Azzera selezione]                                      [Rivedi e libera]
```

La ricerca usa le stesse caselle e mostra la cartella di provenienza. Un figlio coperto da una cartella selezionata espone anche «Incluso in Bozze». Spazio cambia la casella della riga corrente.

**Rivedi e libera**

```text
Rivedi e libera · 2 elementi
Azione  (•) Sposta nel Cestino  ( ) Crea zip verificati

Percorso                         Azione prevista                Su disco
V:\Progetti\Bozze                Sposta nel Cestino                8 MiB
V:\Modelli                       Sposta nel Cestino                4 MiB

Finché gli elementi sono nel Cestino, lo spazio resta occupato.
[Indietro]                                           [Sposta nel Cestino]
```

In modalità zip, ogni riga ammessa mostra «Crea e verifica Bozze.zip, poi sposta gli originali nel Cestino», destinazione, stima e spazio necessario. La revisione avvisa che lo zip non conserva i permessi particolari. Le altre righe restano nell'elenco con «Resta dov'è» e il motivo. Una cartella selezionata è identificata come «Cartella intera, contenuto incluso». Il percorso completo è disponibile anche quando la colonna è stretta.

**Seconda conferma per gli elementi nel Cestino**

```text
Libera subito lo spazio
Dal Cestino verrà eliminato definitivamente:
V:\Progetti\Bozze · circa 8 MiB

Questa eliminazione non si può annullare.
[Lascia nel Cestino]                               [Elimina dal Cestino]
```

**Seconda conferma per gli elementi messi da parte**

```text
Elimina definitivamente gli elementi messi da parte
V:\Modelli · 4 MiB · Il Cestino non ha spazio sufficiente

Gli elementi qui elencati verranno eliminati dalla posizione originale.
Questa eliminazione non si può annullare.
[Lascia dov'è]                                    [Elimina definitivamente]
```

**Avanzamento ed esito**

```text
Spostamento nel Cestino · 1 di 2 elementi esaminati           [Annulla]
```

Durante uno zip: «Creazione e verifica dello zip». Dopo Annulla: «Annullamento in corso». Al termine delle azioni: «Aggiornamento della vista». L'indicatore resta indeterminato quando il totale del lavoro interno è sconosciuto.

```text
Operazione completata in parte
Nel Cestino       circa 8 MiB
Spazio liberato   0 B

V:\Progetti\Bozze    Nel Cestino
V:\Modelli          Messo da parte · Il Cestino non ha spazio sufficiente

Vista aggiornata
[Libera subito lo spazio] [Rivedi gli elementi messi da parte] [Chiudi]
```

L'esito elenca anche gli zip rimasti accanto agli originali, le voci saltate e quelle non raggiunte. Se l'aggiornamento fallisce, l'esito dell'operazione resta visibile con «Vista non aggiornata. Premi F5 per riprovare» e le azioni definitive sono sospese.

Un ramo e una PR per task verso `initial-development`. Le firme indicate in **Produce**, i relativi tipi e varianti e i nomi dei nuovi test sono proposte per l'implementazione. Le firme in **Usa** sono quelle del checkout.

### Task 2.1: Estrarre i dati di revisione dalla CLI

- **Obiettivo** — Portare in `unhoard-app` la proiezione del piano e i criteri di contabilizzazione della scansione.
- **File** — Crea `crates/unhoard-app/src/removal.rs` e `tests/removal.rs`. Modifica `lib.rs`, `Cargo.toml`, `Cargo.lock`, `.github/workflows/app-macos.yml` e `crates/unhoard/src/cli/remove/{report,scanned}.rs`.
- **Interfacce — Usa** `Plan::items(&self) -> &[Item]`, `Plan::included(&self) -> &[Included]`, `Plan::refused(&self) -> &[Refused]`, `Plan::shared(&self) -> &[Shared]` e `Plan::space(&self) -> u64`.
- **Interfacce — Produce** `pub fn describe_plan(plan: &Plan<'_>, all_names: bool) -> PlanDescription` e `pub fn has_all_names(outcome: &ScanOutcome) -> bool`.
- **Decisioni** — `PlanDescription` conserva percorsi in byte, ordine, azioni, inclusioni, rifiuti, avvisi e quote condivise. Il valore lordo viene dai singoli elementi e dalle quote condivise. `Plan::space` dà la stima netta dopo la rimozione definitiva. `Report` continua a dare forma alle stringhe e al JSON CLI.

- [x] **Passo 1:** Scrivere `plan_description_keeps_included_refused_and_shared_rows`. Una cartella e un figlio esplicito producono `1` azione e `1` inclusione. Una voce protetta produce `1` rifiuto. Due nomi selezionati di un file allocato di `4096` byte in due voci producono `1` quota condivisa di `4096` byte e `4096` byte lordi complessivi.
- [x] **Passo 2:** Sostituire in `Report::plan` la derivazione dei dati con la proiezione comune, mantenendo ordine, indici, resa dei percorsi e spaziatura. `has_all_names` vale `true` per `FileIndex` con `0` non leggibili e `false` per `Walk` o `FileIndex` con `1` non leggibile.
- [x] **Passo 3:** Eseguire i test di rimozione CLI, compresi `a_plain_run_reads_like_this` e `json_is_one_object_with_everything_in_it`. Il primo mantiene stdout identico, stderr vuoto ed exit `0`. Su macOS deve passare `cargo nextest run -p unhoard-app`. Includere nei filtri del job le dipendenze condivise introdotte nei task 2.1–2.3.
- [x] **Passo 4:** Commit `Extract shared removal review data`.

### Task 2.2: Estrarre preparazione, controlli e stime zip

- **Obiettivo** — Far preparare alla CLI il piano comune conservando il comportamento di `delete`, `zip` e `duplicates --delete`.
- **File** — Crea `crates/unhoard-app/src/removal/{engine,zip}.rs` e `crates/unhoard-win/src/app_actions.rs`. Modifica `crates/unhoard/src/cli/remove.rs`, `remove/{engine,zip,scanned,report}.rs`, il simulatore `remove/tests/pc.rs`, i manifest interessati e `Cargo.lock`.
- **Interfacce — Usa** `Plan::new(guard: &Guard<'t>, requests: &[Request]) -> Self`, `unopenable_in(tree: &Tree, node: NodeId) -> Option<String>` e `estimate_zip<N: AsRef<[u8]>>(folder: &[N], progress: &Progress) -> Result<Estimate, unhoard_archive::Error>`.
- **Interfacce — Produce** `pub fn prepare<'t, E: RemovalEngine>(engine: &E, guard: &Guard<'t>, requests: &[Request], mode: RemovalMode, progress: &Progress, estimate: impl FnMut(&E, &Tree, NodeId, &Progress) -> Result<u64, unhoard_archive::Error>) -> Result<PreparedReview<'t>, ReviewCancelled>` e `pub fn zip_space_needed(expected: u64) -> u64`.
- **Decisioni** — Estrarre da `Engine` le operazioni comuni in `RemovalEngine`, mantenendo le chiamate Windows in un solo adattatore. La CLI conserva risoluzione dei nomi digitati, scansione, volumi, salvataggio pre-conferma e `watch`. `prepare` mantiene i rifiuti, la ricomparsa di una scelta interna se quella esterna è rifiutata, il controllo dei nomi concorrenti prima della lista e la stima sconosciuta. Il confronto dei nomi e le interrogazioni sul volume restano nell'adattatore, con la semantica Windows attuale.

- [x] **Passo 1:** Scrivere `zip_preflight_preserves_refusals_unknowns_and_space`. Con stima aggregata `1_048_576`, servono `537_971_916` byte. Con `537_971_915` disponibili compare `1` avviso, alla soglia `0`. Uno zip omonimo produce `1` rifiuto e `0` letture per stimare quell'elemento.
- [x] **Passo 2:** Trasferire la preparazione e l'aggregazione per volume. Conservare il controllo reale di spazio in `unhoard-archive`, prima della creazione e durante la scrittura. Trasportare i motivi strutturati fino alla CLI, che applica le stesse parole, la stessa conversione e lo stesso ordine.
- [x] **Passo 3:** Eseguire `a_plain_zip_reads_like_this`, `a_named_folder_inside_a_refused_one_is_zipped`, `a_zip_made_while_others_were_estimated_is_told_before_the_question` e `ctrl_c_while_estimating_does_nothing`. Per l'ultimo, exit `4` e `0` scritture, spostamenti o domande dopo l'annullamento.
- [x] **Passo 4:** Commit `Share removal and zip preparation`.

### Task 2.3: Estrarre esecuzione, seconde revisioni ed esiti

- **Obiettivo** — Far passare la CLI per la sequenza comune, comprese le due azioni definitive.
- **File** — Modifica `crates/unhoard-app/src/removal.rs`, `removal/engine.rs`, `tests/removal.rs`, `crates/unhoard-win/src/app_actions.rs` e `crates/unhoard/src/cli/remove.rs`, `remove/{engine,report}.rs` e i relativi test CLI.
- **Interfacce — Usa** `operate(platform: &WinPlatform, plan: &Plan<'_>, kept_copies: &[unhoard_dupes::Group], progress: &Progress) -> io::Result<Operated<Receipt>>`, `free(platform: &WinPlatform, operated: Operated<Receipt>, consent: Irrevocable, progress: &Progress) -> Released<Receipt>` e `delete_for_good(platform: &WinPlatform, review: SecondReview<'_>, consent: Irrevocable, progress: &Progress) -> io::Result<Outcome<Receipt>>`.
- **Interfacce — Produce** `pub fn execute_review<E: RemovalEngine>(engine: &E, platform: &E::Platform, review: PreparedReview<'_>, groups: &[unhoard_dupes::Group], progress: &Progress) -> std::io::Result<E::Operated>` e `pub fn review_set_aside<'t, E: RemovalEngine>(engine: &E, operated: &E::Operated, guard: &Guard<'t>, platform: &E::Platform, named: &[usize], progress: &Progress) -> std::io::Result<PreparedFinal<E::Second<'t>>>`.
- **Decisioni** — La CLI chiama le fasi comuni nei punti già delimitati da elenco, domande ed esiti. La revisione definitiva riusa le identità dell'operazione originale e la regola sulle copie nominate. L'esecuzione usa il piano già mostrato, con il consenso esplicito al confine tra ciascuna revisione e la sua azione. Le policy CLI per `--yes`, `--dry-run`, terminale, pipe chiuse e `--permanently` restano nel terminale. Le ricevute restano nel valore operativo.

- [x] **Passo 1:** Scrivere `shared_outcome_keeps_the_bin_and_freed_space_apart`. Mezzo di prova con `8192` byte spostati, `4096` messi da parte e `0` liberati. Dopo aver liberato solo la prima voce, i totali sono `0` nel Cestino e `8192` liberati. Un esito parziale senza misura certa aggiunge `0` al totale liberato e mantiene il dettaglio.
- [x] **Passo 2:** Trasferire esecuzione per piano, corrispondenza tra voci ed esiti, preparazione delle seconde liste, aggiornamento degli esiti e contabilità. Conservare i dettagli su zip pubblicato, residui, errori del registro e voci mai iniziate. Far emettere a `Report` gli stessi testi, JSON `format: 1` e codici a partire dai dati comuni.
- [x] **Passo 3:** Aggiungere `removal_transcripts_match_before_and_after_extraction` sul simulatore CLI. Confrontare stdout e stderr byte per byte e gli exit `0`, `1`, `2`, `3`, `4` acquisiti prima del cambio. Includere doppia conferma, pipe chiusa, zip con avviso, due volumi e `duplicates --delete`. Mantenere `permanently_asks_twice_more_with_a_list_for_each` e `ctrl_c_during_the_last_item_leaves_nothing_undone`.
- [x] **Passo 4:** Commit `Share removal execution and outcome handling`.

### Task 2.4: Selezione incrementale in Cartelle e ricerca

- **Obiettivo** — Collegare caselle, barra, tastiera e UI Automation alla stessa selezione del worker.
- **File** — Crea `crates/unhoard-app/src/selection.rs` e `tests/selection.rs`. Modifica `rows.rs`, `session.rs`, `worker.rs`, `text.rs`, `crates/unhoard-ui/src/{model,chrome,grid,input,window}.rs` e `uia/{tree,providers,mod}.rs`.
- **Interfacce — Usa** `RowKey::parts(self) -> (u64, u32)`, `Tree::totals(&self, id: NodeId) -> Totals`, `share_of(part: u64, total: u64) -> Option<u16>` e `accessibility_intent(snapshot: &AccessSnapshot, action: AccessAction) -> Option<InputIntent>`.
- **Interfacce — Produce** `pub(crate) fn toggle(&mut self, tree: &Tree, row: RowKey) -> bool` e `pub(crate) fn summary(&self, total: u64) -> SelectionSummary` su `Selection`. Aggiunge `Command::ToggleChecked { row: RowKey }`, `Command::ClearSelection { generation: u64 }` e `Row::check: CheckState`.
- **Decisioni** — Conservare le radici selezionate e un indice sparso lungo gli antenati. Una cartella grande usa il proprio totale e il costo dipende dagli antenati e dalle selezioni assorbite, senza enumerare il sottoramo. Applicare gli stati alle sole righe della pagina. Il conteggio è quello delle radici che arrivano in revisione. Per i nomi multipli la barra usa l'allocazione attribuita dall'albero e la revisione espone il recupero secondo `Plan`.

- [x] **Passo 1:** Scrivere `checking_a_parent_absorbs_its_child_without_walking_the_tree`. Su un totale di `32768` byte, figlio `4096` dà `1` elemento, `Some(1250)` e padre misto. Selezionare il padre da `8192` dà `1` elemento, `Some(2500)` e figlio incluso. Su `300_000` figli, selezionare il padre visita `0` figli non selezionati.
- [x] **Passo 2:** Scrivere `search_and_folders_share_the_same_check_state`. Spazio sul risultato e un clic sulla sua casella producono ciascuno `1` comando per la stessa chiave. Svuotare la query mantiene `1` selezione. Un doppio clic sulla casella produce al massimo `1` cambio e `0` aperture del ramo.
- [x] **Passo 3:** Esporre `TogglePattern` sulla casella, con `Off`, `On` e `Indeterminate`, distinto dalla selezione UIA della riga corrente. In `checkbox_pattern_distinguishes_current_checked_and_included`, selezionare la riga corrente lascia `0` spunte, il toggle sulla casella ne crea `1` e una casella inclusa o scaduta produce `0` comandi.
- [x] **Passo 4:** Aggiungere `has_selection: bool` a `RefreshState` e scrivere `returning_to_the_window_keeps_a_selection`. Con `1` elemento selezionato `on_refresh_trigger` con `RefreshTrigger::Return` dà `Ignore` anche dopo l'intervallo, con `0` dà `Start`. `Manual` dà `Start` in entrambi i casi.
- [x] **Passo 5:** Eseguire i test di selezione, input, accessibilità e scorrimento. Commit `Add shared folder and search checkboxes`.

### Task 2.5: Legare revisione e conferma alla scansione

- **Obiettivo** — Servire una revisione paginata dal worker e rendere inutilizzabili risposte o conferme superate.
- **File** — Modifica `crates/unhoard-app/src/{host,session,worker,removal}.rs` e `tests/worker.rs`, con il simulatore in `tests/support/mod.rs`.
- **Interfacce — Usa** `WindowApp::submit(&mut self, command: Command) -> Submit`, `WindowApp::try_event_in(&mut self, remaining: &mut usize) -> Option<Envelope>` e `WindowApp::cancel(&mut self)`.
- **Interfacce — Produce** `fn remove(&mut self, scan: &mut OpenedScan, requests: &[Request], mode: RemovalMode, interaction: &mut dyn RemovalInteraction) -> Result<(), RemovalError>` su `Host`, con risposta predefinita di indisponibilità. Su `RemovalInteraction` introduce `fn review(&mut self, review: ReviewSnapshot) -> ReviewAnswer`. Aggiunge `Command::Review { generation: u64, mode: RemovalMode }`, `Command::ReviewPage { id: ReviewId, viewport: Viewport }` e `Command::AnswerReview { id: ReviewId, accept: bool }`.
- **Decisioni** — Il piano resta sullo stack del worker e prende in prestito l'albero. Mentre aspetta la risposta il worker serve pagine, rifiuto e invalidazione dal canale esistente. `ReviewId` identifica sessione, generazione e singola revisione. Solo la pagina visibile attraversa il canale. Il riepilogo è posseduto, con righe e motivi tipizzati. F5 o cambio origine prima della conferma fanno scadere il piano. Il ritorno sulla finestra non aggiorna mentre una revisione o un esito sono aperti.

- [x] **Passo 1:** Scrivere `a_stale_or_repeated_confirmation_never_executes`. Una conferma prima della pubblicazione, una dopo F5, una della modalità precedente e una ripetuta producono complessivamente `0` ulteriori esecuzioni. Una conferma corrente produce `1` esecuzione.
- [x] **Passo 2:** Scrivere `refresh_drive_change_and_restart_clear_the_selection`. Da `2` selezioni, F5 riuscito, F5 fallito con albero conservato, F5 annullato, cambio volume e nuovo processo danno ciascuno `0` selezioni. Dopo F5 fallito le `2` vecchie righe sono ancora visibili e `ToggleChecked` e `Review` producono `0` azioni. Il rifiuto di UAC conserva le `2` selezioni se la scansione è ancora quella corrente.
- [x] **Passo 3:** Riutilizzare la coda e il risveglio esistenti. Una revisione da `300_001` righe con pagina da `24` pubblica `24` righe anche alla fine. Un ID scaduto riceve `0` pagine. La facciata distingue richiesta di pagina, ID della revisione e generazione della scansione.
- [x] **Passo 4:** Eseguire i test del worker con barriere e l'intera suite `unhoard-app` su macOS. Commit `Scope reviews and confirmations to the live scan`.

### Task 2.6: Disegnare e rendere accessibile Rivedi e libera

- **Obiettivo** — Mostrare l'intero piano scorribile, con la destinazione, gli avvisi e una conferma sicura.
- **File** — Crea `crates/unhoard-ui/src/review.rs`. Modifica `model.rs`, `chrome.rs`, `grid.rs`, `input.rs`, `window.rs`, `menus.rs`, `uia/{tree,providers,mod}.rs`, `tests/accessibility.rs` e `crates/unhoard-app/src/text.rs`.
- **Interfacce — Usa** `key_intent(key: Key, state: InputState) -> Option<InputIntent>`, `Controller::command(&mut self, command: Command)` e `accessibility_snapshot(view: ViewState, layout: AccessLayout) -> AccessSnapshot`.
- **Interfacce — Produce** `pub(crate) fn review_intent(key: Key, state: ReviewInput) -> Option<InputIntent>` e i nuovi stati di fuoco per modalità, elenco, Indietro e conferma.
- **Decisioni** — La revisione occupa il corpo della finestra e riusa scorrimento, tema e DPI. Tab e Shift+Tab percorrono i controlli, Su/Giù e Pagina Su/Giù percorrono l'elenco, Inizio/Fine raggiungono gli estremi, Esc torna indietro. Le azioni contestuali `Elimina…` e `Crea zip…` aprono la revisione per la riga se la selezione è vuota, altrimenti per la selezione visibile in barra. Passare da Cestino a zip rigenera la lista e invalida la conferma precedente.

- [x] **Passo 1:** Scrivere `review_starts_on_back_and_shows_every_disposition`. Con `4` selezioni di prova, mostrare `1` azione, `1` inclusione, `1` rifiuto per protezione e `1` rifiuto per incompatibilità. Il primo Invio e il primo Esc danno `0` esecuzioni. Il pulsante di conferma si disabilita se le azioni ammesse sono `0`.
- [x] **Passo 2:** Scrivere `review_accessibility_reads_the_last_row_and_safe_full_path`. Su `257` righe e pagina da `24`, Fine porta alla posizione `257` di `257`. Il nome accessibile e il dettaglio mostrano `a<U+202E>b` con `0` caratteri `U+202E` letterali. Uno switch di modalità impedisce l'invocazione sul vecchio pulsante UIA.
- [x] **Passo 3:** Provare tema chiaro, scuro e contrasto elevato fuori schermo, a `96` e `144` DPI. Il dettaglio conserva avvisi su cloud, permessi, nomi multipli e spazio quando il testo della riga viene accorciato.
- [x] **Passo 4:** Commit `Present the accessible removal review`.

### Task 2.7: Collegare esecutore Windows, avanzamento e annullamento

- **Obiettivo** — Preparare l'adattatore di produzione e mostrare lo stato del lavoro durante i passaggi lenti.
- **File** — Modifica `crates/unhoard-win/src/{app_host,app_actions}.rs`, `crates/unhoard-app/src/{removal,worker,session,text}.rs`, `crates/unhoard-ui/src/{model,chrome,input,window}.rs`, `uia/{tree,providers,mod}.rs` e i test di host, worker e accessibilità.
- **Interfacce — Usa** `protected_places(tree: &Tree, root: &Path) -> Result<Protected, PlacesError>`, `WinPlatform::new(root: &Path, tree: &Tree, volume_id: u64, method: Method) -> io::Result<Self>`, `Progress::items(&self) -> u64` e `Progress::is_cancelled(&self) -> bool`.
- **Interfacce — Produce** `pub fn run_window_removal<E: RemovalEngine>(engine: &E, host: &mut dyn Host, scan: &mut OpenedScan, requests: &[Request], mode: RemovalMode, interaction: &mut dyn RemovalInteraction) -> Result<(), RemovalError>` e `fn work(&mut self, stage: RemovalStage, total: Option<u64>) -> Arc<Progress>` su `RemovalInteraction`.
- **Decisioni** — `WinHost` riverifica l'origine selezionata, usa il percorso esatto della radice scansionata e crea la piattaforma per quell'albero. L'adattatore usa solo le operazioni pubbliche protette. L'osservatore vede i contatori e l'annullamento, mentre albero e host rimangono nel worker. Durante l'esecuzione F5 viene assorbito dall'aggiornamento finale. Cambio origine ed elevazione attendono la fine del lavoro. Chiudere la finestra chiede l'annullamento e rimanda la chiusura fino all'esito del worker, lasciando attivo il ciclo dei messaggi.

- [x] **Passo 1:** Scrivere `cancel_keeps_the_window_responsive_and_stops_before_the_next_item`. Su `3` voci, il primo spostamento riesce, l'annullamento avviene durante la seconda preparazione e la terza resta non raggiunta. Il simulatore registra `1` spostamento, `0` eliminazioni definitive e `0` chiamate di attesa sul thread grafico.
- [x] **Passo 2:** Associare progressi e token di annullamento alla singola fase. Per zip mostrare «Creazione e verifica dello zip» e il numero di elementi esaminati, dato che i byte di scrittura e rilettura usano contatori interni. UIA espone l'indicatore, il conteggio e Annulla. In `action_progress_announces_cancel_once` verificare `1` annuncio di annullamento, `0` altri comandi di annullamento dopo il primo e al massimo `1` annuncio di progresso al secondo.
- [x] **Passo 3:** Eseguire `can_be_cancelled_at_every_stage`, `cancelling_while_the_archive_is_made_leaves_nothing_behind` e `cancelling_once_the_archive_has_its_name_keeps_it_and_the_original`. Prima della pubblicazione, `0` zip finali e originali integri. Dopo la pubblicazione, `1` zip finale e originale ancora presente. Un temporaneo che il sistema non rimuove compare per nome nell'esito.
- [x] **Passo 4:** Commit `Connect guarded Windows actions and cancellation`.

### Task 2.8: Mostrare il risultato e aggiornare davvero la vista

- **Obiettivo** — Attivare Cestino e zip in produzione con un esito completo e una nuova proiezione dell'albero.
- **File** — Modifica `crates/unhoard-app/src/{removal,worker,rows,search,session,text}.rs`, `crates/unhoard-win/src/app_host.rs`, `crates/unhoard-ui/src/{review,model,chrome,input,window}.rs`, `uia/{tree,providers,mod}.rs` e i test worker e UI.
- **Interfacce — Usa** `Host::refresh_scan(&mut self, target: &ScanTarget, scan: &mut OpenedScan, signals: ScanSignals) -> Result<(), HostError>`, `FolderRows::remember(&self, tree: &Tree) -> FolderMemory` e `FolderRows::restore(&mut self, tree: &Tree, memory: FolderMemory)`.
- **Interfacce — Produce** `fn refresh(&mut self, host: &mut dyn Host, scan: &mut OpenedScan) -> Result<(), HostError>` e `fn result(&mut self, result: RemovalResult) -> FollowUp` su `RemovalInteraction`. Aggiunge aggiornamento ed esito all'istantanea della finestra, con pagine per il dettaglio.
- **Decisioni** — Dopo ogni fase confermata che ha chiamato l'esecutore, fare un solo aggiornamento con un token nuovo, anche dopo annullamento o errore. Riutilizzare il percorso F5 per cursore, nuova scansione, ripristino dei rami e riavvio della query. La generazione delle righe avanza a ogni aggiornamento riuscito, anche se la sessione dell'operazione è ancora aperta. Su errore conservare l'esito e mostrare le vecchie righe solo se l'host ha conservato l'albero. Gli avvisi del registro accompagnano il risultato, anche se l'ultimo errore è arrivato dopo una modifica riuscita.

- [x] **Passo 1:** Scrivere `partial_result_refreshes_the_tree_even_after_cancel`. Sul volume finto da `32768`, `8192` byte spostati, `4096` messi da parte e `0` liberati producono `1` aggiornamento. La vecchia chiave è rifiutata, la voce spostata sparisce dalla cartella d'origine e l'elenco recupera il ramo rimasto per percorso. Con aggiornamento fallito si conservano `8192` e `0` nell'esito, `0` caselle attive e `0` conferme definitive invocabili.
- [x] **Passo 2:** Scrivere `zip_result_reports_the_archive_separately_from_the_original`. Con originale da `8192` byte nel Cestino e zip da `2048` byte, la vista mostra `8192` nel Cestino, `0` liberati, `2048` di archivio e `1` nuovo zip nella cartella. Con originale rimasto dov'è, mostrare l'archivio e il motivo, anche se il recupero resta `0`.
- [x] **Passo 3:** Agganciare l'esito allo stato della finestra e al catalogo bilingue. UIA annuncia una volta l'esito e rende leggibili tutte le righe tramite scorrimento. Il fuoco va a Chiudi. La vista resta navigabile dopo la chiusura dell'esito e la selezione resta vuota.
- [x] **Passo 4:** Commit `Report action results and refresh the live view`.

### Task 2.9: Aggiungere le due conferme definitive

- **Obiettivo** — Consentire di liberare i soli elementi di questa operazione che il Cestino permette di ritrovare e di rivedere separatamente quelli messi da parte.
- **File** — Modifica `crates/unhoard-app/src/{removal,session,worker,text}.rs`, `crates/unhoard-win/src/app_actions.rs`, `crates/unhoard-ui/src/{review,model,input,window}.rs`, `uia/{tree,providers}.rs` e i relativi test.
- **Interfacce — Usa** `InBin::receipt(&self) -> Option<&R>`, `Operated::review_again<'t>(&self, guard: &Guard<'t>, platform: &WinPlatform, chosen: &[usize], progress: &Progress) -> io::Result<SecondReview<'t>>` e `Irrevocable::confirmed_by_user() -> Self`.
- **Interfacce — Produce** `pub fn describe_bin_review<E: RemovalEngine>(engine: &E, platform: &E::Platform, operated: &E::Operated) -> BinReview` e `Command::FollowUp { id: OperationId, choice: FollowUp }`. Il comando apre la revisione corrispondente. `AnswerReview` conferma esclusivamente l'ID di quella revisione.
- **Decisioni** — La finestra ottiene la seconda lista del Cestino dalle ricevute della stessa operazione. La funzione protetta verifica di nuovo ricevute, originali e l'eventuale zip da tenere. Per gli elementi messi da parte si usa l'albero appena aggiornato e un nuovo giudizio su protezioni, identità e avvisi. File cambiati, mancanti o protetti sono spiegati ed esclusi. Un rifiuto del Cestino durante uno zip conserva l'originale e segue l'esito zip esistente. Ciascuna conferma definitiva è spendibile una volta e ha il proprio aggiornamento finale.

- [x] **Passo 1:** Scrivere `free_now_only_uses_receipts_from_this_operation`. Con `1` ricevuta dell'operazione da `8192` byte, `1` sua voce senza ricevuta e `1` voce di un'operazione precedente, la lista confermabile contiene `1` voce. Il rifiuto produce `0` eliminazioni. La conferma produce `1` eliminazione, `8192` byte stimati liberati e nessuna modifica alle altre due.
- [x] **Passo 2:** Scrivere `set_aside_requires_a_fresh_list_and_its_own_consent`. Due voci da `4096` byte messe da parte, una sostituita prima della nuova scansione, danno `1` voce ammessa e `1` esclusa. Confermare la lista del Cestino non autorizza alcuna eliminazione dalla posizione originale. La conferma corrente elimina solo la voce ammessa e aggiunge `4096` byte stimati liberati. Rifiutare lascia entrambe dov'erano.
- [x] **Passo 3:** Scrivere `permanent_prompts_focus_the_safe_button`. In entrambi i dialoghi `1` Invio iniziale, `1` Esc o l'invocazione di un vecchio ID UIA danno `0` eliminazioni. Il lettore di schermo riceve l'avviso di irreversibilità e posizione, percorso e motivo di ogni riga. Verificare anche la scadenza degli ID alla chiusura dell'esito, su F5 e al cambio di unità.
- [x] **Passo 4:** Eseguire i test CLI sulle seconde conferme e sulla sostituzione di un elemento già nel Cestino. Commit `Require distinct consent for both permanent actions`.

### Task 2.10: Rendere consultabile il registro delle operazioni

- **Obiettivo** — Aprire dal menu il registro locale già usato da entrambe le interfacce.
- **File** — Modifica `crates/unhoard-app/src/{host,worker,session,text}.rs`, `crates/unhoard-win/src/app_host.rs`, `crates/unhoard-ui/src/{menus,model,review,window}.rs` e `uia/tree.rs`, con test nel worker e nella finestra.
- **Interfacce — Usa** `journal_path() -> Option<PathBuf>` e `read_journal(path: &Path) -> io::Result<History>`.
- **Interfacce — Produce** `fn action_history(&self) -> Result<History, HostError>` su `Host`, `Command::ActionHistory` e un evento paginato con record posseduti da mostrare.
- **Decisioni** — Il worker legge e formatta una pagina alla volta per la finestra, in ordine dal più recente. Mostrare data, percorso, azione, dimensione registrata ed esito. Una chiusura mancante appare come «Esito non registrato». Riutilizzare il contenitore di elenco del risultato e il catalogo bilingue.

- [x] **Passo 1:** Scrivere `history_shows_unfinished_entries_and_damaged_lines`. Con `2` operazioni di prova, `1` con esito mancante e `1` riga danneggiata, mostrare `2` righe, `1` indicazione di esito mancante e `1` avviso. Un registro assente mostra `0` righe e «Nessuna operazione registrata».
- [x] **Passo 2:** Collegare `Registro operazioni` a mouse, tastiera e UIA. Esc restituisce il fuoco al controllo di apertura. Provare nomi con controlli invisibili e lettura di un registro finto con `0` scritture.
- [x] **Passo 3:** Commit `Show the existing operations journal in the window`.

### Task 2.11: Verificare la tappa e provarla con l'utente

- **Obiettivo** — Coprire il flusso completo con dati inventati e verificare il vero Cestino soltanto nei job GitHub.
- **File** — Modifica `crates/unhoard-ui/examples/window_fixture.rs`, `tests/scroll_scale.rs`, `crates/unhoard-win/tests/bin/{operate,program}.rs`, `.github/workflows/virtual-disk.yml` e `docs/window-verification.md`.
- **Interfacce — Usa** `unhoard_ui::run_window(host: Box<dyn Host>, locale: Locale) -> std::io::Result<()>`, `TreeBuilder::new(root_file_id: u64, root_name: &[u8]) -> Self` e `Host::remove` introdotto nel task 2.5.
- **Interfacce — Produce** un'implementazione finta di `Host::remove` e `Host::action_history` nell'esempio, mantenendo la firma di `fixture_host() -> Box<dyn Host>`.
- **Decisioni** — L'esecutore finto usa la stessa sequenza comune e muta solo lo stato in memoria. Volumi e percorsi sono inventati, le azioni shell dell'esempio restano simulate o indisponibili e il registro è in memoria. I test Cestino usano il controllo del volume CI esistente, un processo isolato e file creati dal test.

- [x] **Passo 1:** Aggiungere a `window_fixture` una cartella annidata, un archivio con verifica lenta, una voce in uso, una protetta e una che il Cestino rifiuta. In `fixture_exercises_the_whole_removal_flow_in_memory` eseguire Cestino, zip verificato, annullamento, entrambe le conferme e aggiornamento fallito. Attesi `0` accessi al disco e `0` chiamate alla shell, con gli stessi conteggi dei task 2.8 e 2.9.
- [x] **Passo 2:** Aggiungere nel job Cestino `window_flow_moves_zips_and_frees_only_its_receipts`. Su NTFS, uno zip verificabile e `1` originale nel Cestino dopo la prima conferma. Dopo `Libera subito lo spazio` restano `1` zip e `1` sentinella di un'operazione separata nel Cestino. Il caso del rifiuto è già coperto da `window_deletes_for_good_only_what_the_bin_refused` (task 2.9), con `1` elemento rifiutato, `0` eliminazioni al rifiuto e `1` eliminazione solo dopo la relativa conferma. Riutilizzare la matrice esistente per gli altri file system e le prove con privilegi diversi.
- [x] **Passo 3:** Eseguire `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo nextest run --workspace --profile ci`, il job macOS, `virtual-disk.yml` con `only=scan` e `only=bin` e `release-check.yml` con build ARM64. Ripetere la misura della fase 1 a `144` DPI con caselle visibili. Su `1000` pagine da `64` righe, attesi `64000` formattazioni, `0` ordinamenti aggiuntivi e `0` chiamate disco. Registrare separatamente i p95 di pagina e fotogramma, con gli obiettivi esistenti di `8 ms` e `16,7 ms`.
- [x] **Passo 4:** Commit `Verify the Windows removal workflow`.
- [ ] **Passo 5:** Far provare `cargo run --release -p unhoard-ui --example window_fixture -- --locale it`. Con mouse, tastiera e Narratore, provare selezione annidata tra Cartelle e ricerca, entrambe le seconde conferme con un rifiuto e un'accettazione, zip annullato durante la verifica, aggiornamento fallito, registro, contrasto elevato e scala `150%`. Poi provare il programma vero su una cartella temporanea dedicata, con un elemento nel Cestino, uno zip e un ripristino da Windows. Registrare esiti e riscontro senza percorsi personali prima di chiudere la tappa.

### Rischi e casi limite della tappa

| Caso | Copertura |
|---|---|
| F5, cambio volume o doppio invio fanno agire su una riga riutilizzata | 2.5 · `a_stale_or_repeated_confirmation_never_executes` |
| Tornando sulla finestra la selezione sparisce | 2.4 · `returning_to_the_window_keeps_a_selection` |
| Dopo F5 fallito una casella vecchia sembra ancora utilizzabile | 2.5 · `refresh_drive_change_and_restart_clear_the_selection` |
| Si contano due volte padre e figlio o due nomi dello stesso file | 2.4 · `checking_a_parent_absorbs_its_child_without_walking_the_tree` e 2.1 · `plan_description_keeps_included_refused_and_shared_rows` |
| Un percorso ambiguo, protetto o sostituito raggiunge l'esecutore | 2.6 · `review_starts_on_back_and_shows_every_disposition` e 2.11 · `the_same_path_on_another_volume_is_not_the_item` |
| Quota, Cestino disattivato o percorso troppo lungo fanno sparire un originale senza seconda conferma | 2.11 · `window_deletes_for_good_only_what_the_bin_refused` e `ours::refused::what_the_bin_does_not_take_stays` |
| Lo zip è omonimo o il volume si riempie durante la scrittura | 2.2 · `zip_preflight_preserves_refusals_unknowns_and_space` e 2.7 · `stops_when_the_free_space_runs_low_in_any_phase` |
| L'annullamento durante la verifica lascia residui o un archivio già pubblicato | 2.7 · `can_be_cancelled_at_every_stage` e `cancelling_once_the_archive_has_its_name_keeps_it_and_the_original` |
| Un file in uso viene forzato o le voci successive spariscono dal risultato | 2.7 · `a_file_open_for_writing_is_told_as_in_use` e 2.8 · `partial_result_refreshes_the_tree_even_after_cancel` |
| Un elemento ripristinato, sostituito o di un'altra operazione viene eliminato dal Cestino | 2.9 · `free_now_only_uses_receipts_from_this_operation` e `what_changed_in_the_bin_stays_there_and_is_not_told_as_free` |
| Invio o un comando UIA in ritardo confermano un'eliminazione definitiva | 2.9 · `permanent_prompts_focus_the_safe_button` e `set_aside_requires_a_fresh_list_and_its_own_consent` |

### Fatti del codice da tenere presenti

- Il piano della fase 1 mostra `start_worker` con due argomenti. La firma effettiva richiede anche il callback `wake`. Il task 2.5 si aggancia al risveglio esistente. `crates/unhoard-app/src/session.rs:227`
- `Tree::number()` sopravvive agli aggiornamenti in memoria. La validità delle spunte richiede quindi la generazione della proiezione, distinta dal numero usato per legare il piano alla piattaforma. `crates/unhoard-core/src/tree.rs:372` · `crates/unhoard-app/src/worker.rs:436`
- La specifica parla di rimuovere il temporaneo dopo errore o annullamento. Il codice può riportare un temporaneo residuo e può conservare lo zip finale se il controllo successivo o lo spostamento falliscono. Il risultato del task 2.8 mostra entrambi i casi. `crates/unhoard-archive/src/create.rs:154` · `crates/unhoard-actions/src/run.rs:221` · `crates/unhoard-win/src/act/operate.rs:1041`
- Il rifiuto del Cestino durante uno zip è `Skipped(NoBin)`. Solo `SetAside` entra nella seconda revisione degli originali. La CLI verifica esplicitamente che una cartella da zippare rifiutata dal Cestino resti dov'è. `crates/unhoard-actions/src/run.rs:582` · `crates/unhoard/src/cli/remove/tests/zip.rs:448`
- `Outcome::in_bin` e `Outcome::freed` sono stime dalla scansione. Una scansione per cartelle può ignorare altri nomi dello stesso file, e la dimensione dello zip pubblicato è la lunghezza dell'archivio. Il piano mostra i tre valori con queste qualifiche. `crates/unhoard-actions/src/run.rs:239` · `crates/unhoard-archive/src/create.rs:41`
- Su una scansione per cartelle, `WinPlatform::new` non dispone dell'identità originaria della radice. Una sostituzione della radice sullo stesso volume prima di quella chiamata ricade sui controlli di identità dei singoli elementi. La revisione deve conservare i rifiuti che ne derivano. `crates/unhoard-win/src/act/mod.rs:90`
- La revisione degli elementi messi da parte usa l'identità osservata durante la prima operazione. Se il ripiego cambia il metodo da indice a scansione per cartelle, gli ID delle sottocartelle possono cambiare e l'elemento può richiedere una nuova selezione. `crates/unhoard-win/src/act/operate/forgood.rs:82`

## Fase 3 — Suggerimenti

- **Obiettivo** — Mostrare gruppi Sicuri, Da valutare e Solo informazione, con motivo, conseguenza e spazio. Soltanto i Sicuri sono preselezionati. Le azioni passano da Rivedi e libera.
- **Dalla CLI** — Spostare da `cli/suggest.rs` il giro di domande e risposte, il conteggio e l'ordinamento dei suggerimenti. Restano nella CLI opzioni, testo inglese e schema JSON.
- **Manca al motore della finestra** — Avanzamento e punti di annullamento durante i passaggi lunghi delle regole, esiti posseduti legati alla generazione e integrazione con la selezione. Riusare i fatti Windows, le stime zip e i livelli di `unhoard-rules`.
- **Rischi principali** — Classificare come sicuro un temporaneo senza prova che sia libero, contare due volte lo stesso spazio, applicare una risposta vecchia o proporre dati cloud o di altri utenti.

- [x] **Passo preliminare:** Dettagliare questa tappa in questo piano e mostrarla all'utente.

### Decisioni della tappa

- **Schede** — In alto compaiono `Cartelle` e `Suggerimenti`. Le altre schede si aggiungono con la loro tappa. Cambiare scheda conserva posizione, ricerca e selezione dell'altra.
- **Avvio** — La ricerca parte alla prima apertura della scheda dopo una scansione, non da sola: può leggere il disco per circa un minuto e mezzo. Restano i limiti della CLI, 30 secondi per i file in uso e 60 per le stime zip. Si può annullare e rilanciare.
- **Finestra sempre usabile** — Le regole girano su un thread di appoggio che prende in prestito l'albero. Nel frattempo il worker risponde soltanto ai comandi di lettura, come pagine, ordinamento e ricerca. Aggiornamento, cambio disco, revisione e chiusura annullano prima la ricerca e ne aspettano la fine.
- **Selezione unica** — Alla fine della ricerca i Sicuri entrano nella selezione comune, una sola volta per ricerca, e un avviso dice quanti sono. Chi li toglie non li ritrova spuntati. `Da valutare` parte sempre senza spunte. `Solo informazione` non ha caselle.
- **Una sola azione per revisione** — `Rivedi e libera` manda nel Cestino la selezione, come oggi. Gli zip suggeriti hanno un loro pulsante `Crea zip…` che apre la revisione zip di quel solo gruppo, senza aggiungervi la selezione. Come ogni azione eseguita, anche questa svuota la selezione perché l’albero cambia. Se prima vanno tolti dei file rigenerabili, il pulsante resta spento e il motivo lo dice.
- **Cestino di Windows** — Il suggerimento mostra lo spazio e apre il Cestino in Windows. Unhoard non lo svuota: contiene anche cose messe lì da altri programmi.
- **Spazio** — Tre totali separati, uno per livello. Quello informativo non si somma mai agli altri. Per uno zip si mostra il risparmio stimato.
- **Dopo un'azione o F5** — I suggerimenti della generazione precedente spariscono e la scheda propone di cercare di nuovo.
- **Rimandato alla tappa 5** — `Ignora sempre` e la modifica delle soglie, che richiedono le impostazioni salvate.

### Task 3.1: Estrarre il giro di domande dalla CLI

- **File** — Crea `crates/unhoard-app/src/suggest.rs` e `suggest/tests.rs`. Modifica `crates/unhoard-app/{Cargo.toml,src/lib.rs}`, `.github/workflows/app-macos.yml` e `crates/unhoard/src/cli/{suggest.rs,suggest/tests.rs}`.
- **Produce** `unhoard_app::suggest::{Settled, ZipCount, settle, sum, largest_first}` con le firme di oggi. Restano nella CLI rapporto, testo inglese, JSON e riga di avanzamento.

- [x] **Passo 1:** Spostare funzioni e relativi test senza cambiarli. I test di testo e JSON restano nella CLI e passano senza modifiche.
- [x] **Passo 2:** Eseguire i controlli del workspace e il job macOS.
- [x] **Passo 3:** Commit `Share the questions of the suggestions`.

### Task 3.2: Cercare i suggerimenti accanto alla finestra

- **File** — Crea `crates/unhoard-app/src/suggest/seek.rs`. Modifica `crates/unhoard-app/src/{host,session,worker,suggest}.rs`. Prova in `crates/unhoard-app/tests/worker/suggest.rs`.
- **Produce** `Host::suggester(&self) -> Box<dyn Suggester>`, con `Suggester: Send`, che nel thread di appoggio raccoglie i fatti e risponde alle domande. Comandi `Suggest`, `CancelSuggest` e `SuggestPage`. Evento con avanzamento e pagine possedute, legato a sessione, generazione e numero di ricerca.

- [x] **Passo 1:** Scrivere `pages_and_sorting_answer_while_suggestions_are_sought`, con una risposta finta trattenuta: la pagina arriva prima che la risposta sia rilasciata.
- [x] **Passo 2:** Scrivere `a_refresh_or_a_new_drive_stops_the_search_and_drops_its_answers`, `time_that_runs_out_leaves_review_and_never_safe` e `a_cloud_drive_gets_no_suggestions`.
- [x] **Passo 3:** Implementare e verificare che un panico del thread di appoggio diventi un errore mostrato, con l'albero intatto.
- [x] **Passo 4:** Commit `Seek suggestions beside the view`.

### Task 3.3: Motivo e conseguenza nelle due lingue

- **File** — Crea `crates/unhoard-app/src/text/suggestion.rs`. Modifica `crates/unhoard-app/src/text.rs`. Prova `crates/unhoard-app/tests/text.rs`.
- **Produce** titolo, motivo, conseguenza e nome del livello per ogni `RuleId`, in italiano e inglese. La CLI conserva i suoi testi.

- [x] **Passo 1:** Scrivere `every_rule_says_why_and_what_happens_in_both_languages`, che percorre tutte le regole, e `an_unchecked_use_is_said_and_never_called_safe`.
- [x] **Passo 2:** Implementare i testi. Per gli elementi sincronizzati dire che si eliminano anche dal cloud.
- [x] **Passo 3:** Commit `Explain suggestions in both languages`.

### Task 3.4: Preselezione e passaggio alla revisione

- **File** — Modifica `crates/unhoard-app/src/{selection,session,suggest,worker}.rs` e `suggest/seek.rs`. Prova `crates/unhoard-app/tests/worker/suggest.rs`.
- **Produce** casella di gruppo a tre stati e casella per elemento sulla selezione comune, e `Command::ReviewSuggestedZip`.

- [x] **Passo 1:** Scrivere `only_safe_suggestions_are_checked_and_only_once`, `a_suggestion_inside_a_checked_folder_is_not_counted_twice` e `an_information_can_never_be_checked`.
- [x] **Passo 2:** Scrivere `a_suggested_zip_leaves_the_selection_alone_and_waits_for_what_goes_first`.
- [x] **Passo 3:** Implementare sopra `Selection`, con le stesse protezioni e la stessa revisione della tappa 2.
- [x] **Passo 4:** Commit `Select suggestions through the shared selection`.

### Task 3.5: Scheda Suggerimenti

- **File** — Crea `crates/unhoard-ui/src/suggestions.rs`. Modifica `crates/unhoard-ui/src/{chrome,input,model,window,uia,background,grid,review}.rs`, `model/fixture.rs`, `examples/window_fixture.rs` (con `examples/support/suggestions.rs`), i testi in `crates/unhoard-app/src/text/` e `crates/unhoard-win/src/shell.rs` per aprire il Cestino.

- [x] **Passo 1:** Disegnare le schede e i tre gruppi con motivo, conseguenza, spazio, caselle ed elementi apribili. Coprire attesa, annullamento, nessun suggerimento ed errore.
- [x] **Passo 2:** Verificare mouse, tastiera, UIA, tema chiaro e scuro, contrasto elevato, finestra stretta e scala `150%`. Il passaggio tra schede conserva fuoco e posizione.
- [x] **Passo 3:** Dare alla demo suggerimenti inventati di tutti i livelli, uno zip che aspetta e una ricerca lenta da annullare.
- [x] **Passo 4:** Commit `Show suggestions in the window`.

### Task 3.6: Fatti di Windows

- **File** — Modifica `crates/unhoard-win/src/app_host.rs`. Prova nei test di `unhoard-win` e in `.github/workflows/virtual-disk.yml`.

- [x] **Passo 1:** Collegare `protected_places` e `Known` a `Suggester`. Scrivere `the_window_suggests_what_the_command_line_does` su una cartella creata dal test.
- [x] **Passo 2:** Nei job Cestino scrivere `a_suggested_item_that_changed_or_is_open_stays`: un elemento modificato o aperto dopo la ricerca non viene spostato.
- [x] **Passo 3:** Commit `Answer the suggestions from Windows`.

### Task 3.7: Verificare la tappa e provarla con l'utente

- [x] **Passo 1:** Ripetere le misure di scorrimento durante una ricerca, con gli stessi obiettivi. Aggiornare `docs/window-verification.md`.
- [x] **Passo 2:** Eseguire i controlli del workspace, macOS, `virtual-disk.yml` con `only=scan` e `only=bin` e `release-check.yml`.
- [ ] **Passo 3:** Provare con l'utente su esempi fittizi spiegazioni, preselezione, zip e passaggio a Rivedi e libera. Poi solo la lettura dei suggerimenti sul suo disco, senza confermare nulla.

## Fase 4 — Duplicati

- **Obiettivo** — Ricerca su richiesta, limitabile a una cartella, con annullamento e ripresa, gruppi ordinati per spazio recuperabile, cammini, date e anteprima immagini. La proposta di copia da tenere è spiegata e la selezione iniziale è vuota.
- **Dalla CLI** — Spostare da `cli/duplicates.rs` la ricerca, la gestione delle impronte, le esclusioni e l'ordine dei gruppi. Spostare da `cli/remove/copies.rs` le decisioni condivise sulle copie da tenere. Conservare argomenti, dialoghi e risultati della CLI.
- **Manca al motore della finestra** — Gruppi e anteprime paginati per generazione, coordinamento di gruppi e modifiche dell'albero e stato per la ripresa. Riusare ricerca, verifica e persistenza delle impronte.
- **Rischi principali** — Ultima copia rimossa, copia rimasta cambiata, gruppi annidati contati due volte, hard link scambiati per duplicati e lettura di un segnaposto cloud.

- [x] **Passo preliminare:** Dettagliare questa tappa in questo piano e mostrarla all'utente.

### Decisioni della tappa

- **Scheda** — `Duplicati` si aggiunge accanto a `Cartelle` e `Suggerimenti`. Cambiare scheda conserva posizione e selezione delle altre.
- **Avvio** — La ricerca parte solo con il pulsante `Cerca duplicati`, mai da sola, perché legge il contenuto dei file. Prima si sceglie dove: tutta la scansione oppure la cartella corrente di `Cartelle`. La soglia resta 1 MB, come nella CLI; si potrà cambiare dalla tappa 5.
- **Dove non cerca** — Le stesse esclusioni della CLI: posti protetti, parti interne dei progetti e file che stanno solo nel cloud, che non vengono mai scaricati. Una riga dice che cosa è rimasto fuori.
- **Annullamento e ripresa** — L'avanzamento mostra file e byte letti. Se si annulla, le impronte già calcolate restano salvate e la ricerca successiva riparte da lì. È lo stesso archivio della CLI.
- **Finestra sempre usabile** — La ricerca usa il thread di appoggio dei suggerimenti. Ne gira una sola per volta: chiedere i duplicati durante la ricerca dei suggerimenti, o il contrario, lo dice e non interrompe nulla.
- **Gruppi** — Ordinati per spazio recuperabile. Ogni gruppo si apre sulle sue copie con percorso, data e dimensione. La prima è quella proposta da tenere, con il motivo. Cartelle identiche sono un solo gruppo.
- **Selezione** — All'inizio è vuota. Il pulsante `Seleziona le altre copie` del gruppo spunta tutte tranne quella proposta. Si può anche scegliere a mano: l'ultima copia senza spunta non si può spuntare, e la casella dice perché. È la selezione comune alle altre schede.
- **Gruppi uno dentro l'altro** — Una sola operazione non può togliere da una cartella e anche da ciò che contiene. Dopo una scelta in un gruppo, i gruppi sovrapposti hanno le caselle spente con il motivo e tornano disponibili alla ricerca successiva.
- **Protezione** — I gruppi da cui si è scelto qualcosa arrivano fino all'esecutore, che prima di ogni spostamento confronta di nuovo la copia rimasta. Se è cambiata o sparita, l'altra resta al suo posto e il risultato lo dice. Vale anche se la stessa copia viene spuntata da `Cartelle`, finché il gruppo è tra quelli scelti.
- **Solo Cestino** — Da questa scheda non si propongono zip. L'eliminazione definitiva segue la seconda conferma della tappa 2.
- **Anteprima** — Solo della riga corrente e solo per le immagini che Windows sa aprire, su un thread proprio, con un limite di dimensione. Un file nel cloud o cambiato dopo la scansione non viene aperto. Se l'immagine non si legge, resta l'icona testuale del tipo e non compare alcun errore.
- **Dopo un'azione o F5** — I gruppi spariscono e la scheda propone di cercare di nuovo. Con le impronte salvate la seconda ricerca è breve.

### Task 4.1: Estrarre la ricerca e le regole di scelta dalla CLI

- **File** — Crea `crates/unhoard-app/src/duplicates.rs` e `duplicates/tests.rs`, `crates/unhoard-win/src/duplicates.rs`. Modifica `crates/unhoard/src/cli/{duplicates.rs,remove/copies.rs}`, `crates/unhoard-app/{Cargo.toml,src/lib.rs}` e `.github/workflows/app-macos.yml`.
- **Produce** In `unhoard-app` l'ordine dei gruppi e delle copie e la regola dei gruppi sovrapposti. In `unhoard-win` la ricerca con esclusioni, lettori e impronte. Restano nella CLI domande, testo inglese e JSON.

- [x] **Passo 1:** Spostare funzioni e relativi test senza cambiarli. I test di testo, JSON e dialogo della CLI passano senza modifiche.
- [x] **Passo 2:** Eseguire i controlli del workspace e il job macOS.
- [x] **Passo 3:** Commit `Share the search for duplicates`.

### Task 4.2: Cercare i duplicati accanto alla finestra

- **File** — Modifica `crates/unhoard-app/src/{host,session,worker,duplicates}.rs` e `crates/unhoard-win/src/app_host.rs`. Crea `crates/unhoard-app/src/duplicates/seek.rs` e `crates/unhoard-win/src/app_duplicates.rs`. Prova in `crates/unhoard-app/tests/worker/duplicates.rs` e `crates/unhoard/tests/duplicates.rs`.
- **Produce** Comandi `FindDuplicates { within, limit }`, `CancelDuplicates`, `DuplicatesPage` e `SetGroupOpen`. Evento con avanzamento e pagine possedute, legato a sessione, generazione e numero di ricerca.

- [x] **Passo 1:** Scrivere `pages_answer_while_duplicates_are_sought` e `a_stopped_search_keeps_its_fingerprints`, con letture finte trattenute.
- [x] **Passo 2:** Aggiornamento, cambio disco, revisione e chiusura annullano la ricerca e ne aspettano la fine. Un risultato vecchio non viene mai mostrato.
- [x] **Passo 3:** Scrivere `the_window_finds_the_duplicates_of_the_command_line` su una cartella creata dal test.
- [x] **Passo 4:** Commit `Look for duplicates beside the window`.

### Task 4.3: Scegliere le copie senza perdere l'ultima

- **File** — Modifica `crates/unhoard-app/src/{duplicates,selection,worker}.rs`, `crates/unhoard-app/src/removal/execute.rs` e `crates/unhoard-app/src/host.rs`. Prova nei test del worker e in `crates/unhoard-win/tests/bin/operate.rs`.
- **Produce** Comandi `ToggleCopy` e `ToggleOtherCopies`. `Host::remove` riceve i gruppi da cui si è scelto e li passa a `operate`, che oggi dalla finestra riceve un elenco vuoto.

- [x] **Passo 1:** Scrivere `the_last_copy_cannot_be_checked`, `overlapping_groups_wait_for_the_next_search` e `the_groups_of_the_chosen_copies_reach_the_engine`. Provare anche la spunta messa da `Cartelle` sulla copia rimasta.
- [x] **Passo 2:** Nei job Cestino scrivere `a_copy_stays_if_the_one_to_keep_changed`: se la copia da tenere cambia dopo la revisione, l'altra non viene spostata.
- [x] **Passo 3:** Commit `Never let the last copy go`.

### Task 4.4: Anteprima delle immagini

- **File** — Crea `crates/unhoard-win/src/act/preview.rs`. Modifica `crates/unhoard-app/src/{duplicates/seek,session,worker}.rs`. Il thread sta nella logica comune (`duplicates/preview.rs`), così serve anche al Mac; la finestra la chiede dal task 4.5.
- **Produce** Un'immagine ridotta posseduta per la riga corrente, con i componenti di Windows, annullata quando la riga cambia.

- [x] **Passo 1:** Provare su immagini create dal test: formato valido, file troncato, dimensioni dichiarate enormi, file cambiato e segnaposto cloud, che non viene letto.
- [x] **Passo 2:** Commit `Preview the image of a copy`.

### Task 4.5: Scheda Duplicati

- **File** — Crea `crates/unhoard-ui/src/duplicates.rs` e `examples/support/duplicates.rs`. Modifica `crates/unhoard-ui/src/{chrome,input,model,window,uia}.rs`, `model/fixture.rs`, `examples/window_fixture.rs` e i testi in `crates/unhoard-app/src/text/`.

- [x] **Passo 1:** Disegnare scelta di dove cercare, avanzamento, gruppi, dettaglio con anteprima e pulsante del gruppo. Estrarre da `suggestions.rs` ciò che le due liste hanno in comune.
- [x] **Passo 2:** Verificare mouse, tastiera, UIA, temi, contrasto elevato, finestra stretta e scala `150%`.
- [x] **Passo 3:** Dare alla demo gruppi inventati di file, cartelle e immagini, gruppi sovrapposti e una ricerca lenta da annullare.
- [x] **Passo 4:** Commit `Show duplicates in the window`.

### Task 4.6: Verificare la tappa e provarla con l'utente

- [x] **Passo 1:** Ripetere le misure di scorrimento durante una ricerca, con gli stessi obiettivi. Aggiornare `docs/window-verification.md`.
- [x] **Passo 2:** Eseguire i controlli del workspace, macOS, `virtual-disk.yml` e `release-check.yml`.
- [ ] **Passo 3:** Provare con l'utente ricerca limitata, anteprima, proposta di copia e rifiuto di selezionare tutte le copie, sulla demo e poi su una cartella di prova.

## Fase 5 — Mappa e impostazioni

- **Obiettivo** — Mappa proporzionale allo spazio su disco, colorata per tipo di file, con la stessa selezione di Cartelle. Impostazioni per tema, avvio, soglie, elementi da ignorare e dimensione del registro modifiche.
- **Dalla CLI** — Nessuno spostamento. La CLI conserva testi, JSON, codici di uscita e soglie di oggi: le impostazioni valgono per la finestra.
- **Manca al motore della finestra** — Tipo di un file dalla sua estensione, disposizione dei rettangoli e ricerca di quello sotto il puntatore, impostazioni salvate.
- **Rischi principali** — Mappa lenta su cartelle grandi, selezione diversa tra le schede, impostazioni danneggiate, registro ingrandito senza consenso e colori poco leggibili.

- [x] **Passo preliminare:** Dettagliare questa tappa in questo piano, mostrarla e farla approvare all'utente.

### Decisioni della tappa

- **Ordine** — Prima le impostazioni, poi la mappa. Così `Ignora sempre` e le soglie, attese dalle tappe 3 e 4, arrivano per prime.
- **Scheda Mappa** — Sta tra `Cartelle` e `Suggerimenti` e mostra la cartella in cui ci si trova. Ogni sottocartella è un riquadro con il suo nome e dentro i suoi elementi, per un solo livello. Il resto si vede entrando.
- **Elementi piccoli** — Quelli troppo piccoli per essere visti o toccati si raccolgono in un solo riquadro `Altri N elementi`, con la loro somma. I riquadri disegnati hanno un limite fisso, anche in cartelle con centinaia di migliaia di file.
- **Clic** — Un clic rende corrente il riquadro e ne mostra sotto nome, spazio, tipo e data. La spunta si mette con la casella del dettaglio, con `Spazio` o con `Ctrl+clic`, così un clic per curiosare non sceglie nulla da eliminare. Approvato dall’utente il 2027-01-01, al posto del clic per selezionare.
- **Entrare e uscire** — Doppio clic o `Invio` entra, il percorso in alto e `Backspace` tornano indietro. `Cartelle` e `Mappa` conservano la stessa posizione e la stessa selezione.
- **Colori** — Otto tipi: video, immagini, audio, documenti, archivi, programmi, file di Windows e altro. La legenda li nomina e il dettaglio scrive il tipo, quindi il colore non è mai l'unica informazione. A contrasto elevato restano soltanto bordi e testi.
- **Pagina delle impostazioni** — Si apre da un pulsante nella barra in alto. Ogni modifica vale e si salva subito, e un pulsante riporta ai valori iniziali.
- **Che cosa si può cambiare** — Tema (di Windows, chiaro, scuro), richiesta dei diritti di amministratore all'avvio, dimensione minima dei duplicati e soglie dei suggerimenti da valutare: file grandi, download vecchi, programmi di installazione scaricati, progetti fermi, cartelle da zippare. Le soglie di ciò che è `Sicuro` restano fisse, perché proteggono i file ancora in uso. I progetti fermi entrano tra i `Sicuri`, quindi la loro attesa si può soltanto allungare oltre i 30 giorni iniziali.
- **Dove si salvano** — In un file leggibile nella cartella dati di Unhoard, scritto per intero prima di sostituire il precedente. Se è danneggiato la finestra parte con i valori iniziali, lo dice e conserva da parte il file rovinato. Un valore fuori dai limiti torna a quello iniziale, gli altri restano.
- **Ignora sempre** — È nel menu di una riga di `Cartelle` e nel dettaglio di un suggerimento. L'elemento e ciò che contiene non compaiono più tra suggerimenti e duplicati, ma contano ancora nello spazio occupato. L'elenco si vede nelle impostazioni, dove ogni voce si può togliere.
- **Registro modifiche** — Le impostazioni spiegano che un registro più grande permette riaperture rapide anche dopo molta attività, e mostrano la dimensione attuale. Si può soltanto ingrandire, a una misura scelta tra poche, dopo una conferma che dice disco, dimensione e spazio usato. Servono i diritti di amministratore. Mai da solo.

### Task 5.1: Modello e salvataggio delle impostazioni

- **File** — Crea `crates/unhoard-app/src/settings.rs` e `crates/unhoard-win/src/settings.rs` con le loro prove. Modifica `crates/unhoard-app/src/{host,session,worker}.rs` e `crates/unhoard-win/src/app_host.rs`.
- **Produce** `Settings` con valori iniziali uguali a quelli di oggi, limiti per ogni valore, lettura e scrittura attraverso `SettingsStore`, `WindowApp::change_setting` e l'evento con l'esito del salvataggio. Una modifica vale subito, anche durante una scansione, e si salva su un thread proprio.

- [x] **Passo 1:** Provare file assente, danneggiato, di una versione successiva, con un valore fuori dai limiti e con un salvataggio interrotto.
- [x] **Passo 2:** Implementare il modello nella logica comune e il file in `unhoard-win`.
- [x] **Passo 3:** Commit `Keep the settings of the window`.

### Task 5.2: Soglie ed elementi ignorati nelle ricerche

- **File** — Modifica `crates/unhoard-app/src/{suggest,duplicates,worker}.rs`, `crates/unhoard-win/src/{app_suggest,app_duplicates}.rs` e i testi.
- **Produce** Soglie e dimensione minima scelte dall'utente, `Command::Ignore` e `Command::StopIgnoring`. I percorsi ignorati si cercano nell'albero a ogni ricerca.

- [x] **Passo 1:** Provare che i motivi mostrino le soglie scelte, che un elemento ignorato e il suo contenuto manchino da entrambe le ricerche, che un percorso sparito non dia errore e che la CLI dia gli stessi risultati di prima.
- [x] **Passo 2:** Implementare. Cambiare una soglia o ignorare un elemento toglie i risultati ormai vecchi e propone una nuova ricerca, senza toccare la selezione fatta a mano.
- [x] **Passo 3:** Commit `Search with the chosen thresholds`.

### Task 5.3: Pagina delle impostazioni

- **File** — Crea `crates/unhoard-ui/src/settings.rs`. Modifica `crates/unhoard-ui/src/{chrome,input,model,window,theme,uia}.rs` e la demo.

- [x] **Passo 1:** Disegnare pagina, scelte, elenco degli ignorati e ritorno ai valori iniziali. Aggiungere `Ignora sempre` al menu delle righe e al dettaglio dei suggerimenti.
- [x] **Passo 2:** Verificare mouse, tastiera, UIA, temi, contrasto elevato, finestra stretta e scala `150%`. Il tema cambia senza riavviare.
- [x] **Passo 3:** Commit `Change the settings in the window`.

### Task 5.4: Dimensione del registro modifiche

- **File** — Modifica `crates/unhoard-win/src/ntfs/journal.rs`, `crates/unhoard-app/src/{host,session,worker}.rs`, la pagina delle impostazioni e `.github/workflows/virtual-disk.yml`.

- [x] **Passo 1:** Provare su un disco virtuale in CI ingrandimento, rifiuto di rimpicciolire, mancanza di diritti, disco senza registro e riapertura rapida ancora valida subito dopo.
- [x] **Passo 2:** Implementare lettura e ingrandimento, con conferma legata a disco e misura. Mai su questo PC durante le prove.
- [x] **Passo 3:** Commit `Enlarge the change journal on request`.

### Task 5.5: Calcolo della mappa

- **File** — Crea `crates/unhoard-app/src/map.rs` con `map/{kind,layout,tests}.rs`. Modifica `crates/unhoard-app/src/{session,worker}.rs`.
- **Produce** Tipo di un file, rettangoli di una cartella per una dimensione data e pagina della mappa con caselle e nomi. Nessun codice di sistema: serve anche al Mac.

- [x] **Passo 1:** Provare aree proporzionali, somma uguale alla cartella, nessuna sovrapposizione, file vuoti, un solo elemento enorme, elementi raccolti e risultato ripetibile.
- [x] **Passo 2:** Implementare. Su `300_000` elementi il ricalcolo resta sotto `50 ms` al 95º percentile, in build release.
- [x] **Passo 3:** Commit `Lay out the map of a folder`.

### Task 5.6: Scheda Mappa

- **File** — Crea `crates/unhoard-ui/src/map.rs`. Modifica `crates/unhoard-ui/src/{chrome,input,model,window,theme,uia}.rs` e la demo.

- [ ] **Passo 1:** Disegnare riquadri, legenda, dettaglio e percorso. Le frecce passano al riquadro vicino in quella direzione.
- [ ] **Passo 2:** Verificare selezione e posizione comuni con `Cartelle`, UIA, contrasto dei testi su ogni colore, contrasto elevato, finestra stretta e scala `150%`.
- [ ] **Passo 3:** Commit `Show the map of a folder`.

### Task 5.7: Verificare la tappa e provarla con l'utente

- [ ] **Passo 1:** Misurare il disegno della mappa con l'obiettivo di `16,7 ms` e aggiornare `docs/window-verification.md`.
- [ ] **Passo 2:** Eseguire i controlli del workspace, macOS, `virtual-disk.yml` e `release-check.yml`.
- [ ] **Passo 3:** Provare con l'utente mappa, navigazione da tastiera, modifica delle soglie, elemento ignorato e spiegazione del registro modifiche.
