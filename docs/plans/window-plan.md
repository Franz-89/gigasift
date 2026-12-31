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

- [ ] **Passo 1:** Dettagliare questa tappa in questo piano e mostrarla all'utente.
- [ ] **Passo 2:** Estrarre la sequenza comune e verificare con un host finto il rifiuto, il risultato parziale, l'annullamento e l'aggiornamento. Eseguire i test CLI esistenti e quelli del Cestino sui dischi virtuali GitHub.
- [ ] **Passo 3:** Provare con l'utente su cartelle temporanee dedicate una selezione annidata, un'anteprima, uno zip verificato, un annullamento e un elemento lasciato da parte.

## Fase 3 — Suggerimenti

- **Obiettivo** — Mostrare gruppi Sicuri, Da valutare e Solo informazione, con motivo, conseguenza e spazio. Soltanto i Sicuri sono preselezionati. Le azioni passano da Rivedi e libera.
- **Dalla CLI** — Spostare da `cli/suggest.rs` il giro di domande e risposte, il conteggio e l'ordinamento dei suggerimenti. Restano nella CLI opzioni, testo inglese e schema JSON.
- **Manca al motore della finestra** — Avanzamento e punti di annullamento durante i passaggi lunghi delle regole, esiti posseduti legati alla generazione e integrazione con la selezione. Riusare i fatti Windows, le stime zip e i livelli di `unhoard-rules`.
- **Rischi principali** — Classificare come sicuro un temporaneo senza prova che sia libero, contare due volte lo stesso spazio, applicare una risposta vecchia o proporre dati cloud o di altri utenti.

- [ ] **Passo 1:** Dettagliare questa tappa in questo piano e mostrarla all'utente.
- [ ] **Passo 2:** Estrarre il giro comune, collegarlo alla revisione e provare con fatti finti le tre classi, un'attesa scaduta, una generazione sostituita e una cartella cloud.
- [ ] **Passo 3:** Provare con l'utente su esempi fittizi spiegazioni, preselezione e passaggio a Rivedi e libera.

## Fase 4 — Duplicati

- **Obiettivo** — Ricerca su richiesta, limitabile a una cartella, con annullamento e ripresa, gruppi ordinati per spazio recuperabile, cammini, date e anteprima immagini. La proposta di copia da tenere è spiegata e la selezione iniziale è vuota.
- **Dalla CLI** — Spostare da `cli/duplicates.rs` la ricerca, la gestione delle impronte, le esclusioni e l'ordine dei gruppi. Spostare da `cli/remove/copies.rs` le decisioni condivise sulle copie da tenere. Conservare argomenti, dialoghi e risultati della CLI.
- **Manca al motore della finestra** — Gruppi e anteprime paginati per generazione, coordinamento di gruppi e modifiche dell'albero e stato per la ripresa. Riusare ricerca, verifica e persistenza delle impronte.
- **Rischi principali** — Ultima copia rimossa, copia rimasta cambiata, gruppi annidati contati due volte, hard link scambiati per duplicati e lettura di un segnaposto cloud. Il confronto tra volumi richiede una scelta esplicita e l'avviso sui backup.

- [ ] **Passo 1:** Dettagliare questa tappa in questo piano e mostrarla all'utente.
- [ ] **Passo 2:** Estrarre la ricerca comune, collegare gruppi e proposte alla revisione e verificare di nuovo la copia rimasta prima di agire. Provare annullamento, ripresa e copia cambiata su file creati dal test.
- [ ] **Passo 3:** Provare con l'utente ricerca limitata, anteprima, proposta di copia e rifiuto di selezionare tutte le copie.

## Fase 5 — Mappa e impostazioni

- **Obiettivo** — Mappa proporzionale ai byte allocati, colori per tipo, clic per selezionare e doppio clic per entrare, con la stessa selezione di Cartelle. Impostazioni per tema, soglie, esclusioni permanenti e dimensione del registro modifiche.
- **Dalla CLI** — Nessun nuovo spostamento previsto. Riusare formati, selezione, protezioni e contratti già estratti nelle tappe precedenti.
- **Manca al motore della finestra** — Classificazione per estensione, layout e hit test della mappa, aggregazione delle aree troppo piccole, navigazione accessibile e modello di impostazioni persistenti. La modifica del registro richiede un'operazione Windows esplicita e confermata.
- **Rischi principali** — Layout lento su cartelle grandi, selezione discordante tra viste, impostazioni danneggiate, aumento del registro senza consenso e contrasto insufficiente nella mappa.

- [ ] **Passo 1:** Dettagliare questa tappa in questo piano e mostrarla all'utente.
- [ ] **Passo 2:** Implementare mappa e impostazioni con dati sintetici, provare selezione condivisa, zoom, contrasto e rilettura dopo un salvataggio interrotto. Verificare la modifica del registro soltanto in CI su un disco virtuale.
- [ ] **Passo 3:** Provare con l'utente mappa, navigazione da tastiera, modifica delle soglie, esclusione permanente e spiegazione del registro modifiche.
