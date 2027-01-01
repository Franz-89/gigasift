# Programmi da disinstallare — piano di implementazione

- **Obiettivo** — Elencare i programmi installati con spazio, ultimo uso e data, indicare quelli poco usati e avviarne la disinstallazione, dalla finestra e dalla riga di comando. Dopo la disinstallazione, proporre le cartelle rimaste.
- **Architettura** — Elenco, regole, ordinamento e stato stanno in `unhoard-app`, senza concetti di Windows, così il Mac li riusa. `unhoard-win` legge il registro, le app dello Store e le tracce d'uso e avvia i disinstallatori. CLI e finestra usano le stesse funzioni.
- **Spec** — [Documento di progetto](../superpowers/specs/2026-12-27-unhoard-design.md), sezioni 8, 10 e 11. Le differenze sono nella sezione "Che cosa cambia rispetto al progetto".
- **Per chi esegue** — Un task alla volta, un commit o più per task, con PR verso `initial-development`. Le caselle si spuntano solo a passo verificato.

## Che cosa si è misurato

Letto senza modificare nulla su un PC reale, il 2027-01-01. Solo conteggi.

- 103 programmi visibili nel registro, 82 togliendo librerie condivise, runtime e SDK. Altre 154 voci sono componenti che Windows nasconde.
- Delle 82, 61 hanno una cartella riconoscibile: 37 la dichiarano, 24 si ricavano dall'icona o dal disinstallatore. Delle 103, 40 non dichiarano la dimensione e 38 la data.
- Solo 20 programmi su 82 lasciano una traccia d'uso. Tra i 9 che dichiarano almeno 500 MB, 5 non ne hanno.
- 10 comandi di disinstallazione hanno spazi e nessuna virgoletta. 3 sono indirizzi di un negozio di giochi (`steam://`). 6 programmi MSI registrano il comando che modifica invece di quello che rimuove.
- 48 app dello Store si possono rimuovere, su 147 pacchetti.

## Che cosa cambia rispetto al progetto

- **Senza traccia d'uso, nessun suggerimento.** Il progetto suggeriva anche i programmi con uso "non rilevato" installati da oltre 90 giorni. Con tre programmi su quattro senza traccia, proporrebbe anche quelli usati ogni giorno. Questi restano in elenco con "non rilevato" e si possono ordinare per spazio.
- **Il disinstallatore parte con i diritti normali dell'utente**, come dalle Impostazioni di Windows, anche se Unhoard è amministratore. Chi ha bisogno di più diritti li chiede a Windows. Motivo: i comandi dei programmi di un solo utente possono essere riscritti da qualunque programma, che così otterrebbe i diritti di amministratore.
- **La fine si riconosce dal registro**, non dal processo: molti disinstallatori avviano una copia di sé e terminano subito.

## Vincoli globali

- Mai opzioni silenziose: non si usa `QuietUninstallString`. Un solo programma alla volta.
- Il registro di Windows si legge e basta. Unhoard non toglie voci, servizi o attività.
- Ogni comando è mostrato per quello che è: se non si riesce a interpretarlo con certezza, non si avvia e si propone `Apri le impostazioni di Windows`.
- Componenti nascosti da Windows, framework e app non rimovibili non compaiono. Visual C++, .NET, WebView2, driver e simili compaiono solo con `Mostra componenti` e non sono mai suggeriti.
- Mai "mai usato": solo una data o "non rilevato".
- `unhoard-app` compila e passa i test su macOS. I testi sono in italiano e inglese, la CLI in inglese. I comandi già esistenti conservano testi, JSON e codici di uscita.
- Nei test nessun programma vero viene disinstallato. Un programma finto, creato dal test, esiste solo nei job di GitHub. Nessun nome di programma dell'utente nel repository.
- Nessuna rete, nemmeno per icone o descrizioni.

## Casi da non dimenticare

- Comando senza virgolette con spazi e due file possibili — `an_ambiguous_command_is_not_run`, task 1.2.
- Due programmi nella stessa cartella, o uno dentro l'altro: lo spazio non si conta due volte e la cartella non è mai un residuo — `a_shared_folder_belongs_to_nobody`, task 1.3.
- Cartella dichiarata che è una radice, `Program Files` o un profilo — `a_folder_too_general_is_not_measured`, task 1.3.
- Finestra del disinstallatore chiusa senza disinstallare — `a_cancelled_uninstall_keeps_the_program`, task 2.2.
- Voce cambiata tra l'elenco e il clic, per esempio dopo un aggiornamento — `a_changed_entry_is_not_uninstalled`, task 2.1.

## Fase 1 — Elenco e riga di comando

Alla fine `unhoard programs` mostra l'elenco, senza poter disinstallare.

### Task 1.1: Tipi comuni ed elenco

- **File** — Nuovi `crates/unhoard-app/src/programs.rs` e `programs/tests.rs`. Aggiornare la sezione 10 del documento di progetto.
- **Produce** — `Program { id: ProgramId, name, publisher, version, folder: Option<String>, declared: Option<u64>, installed: Option<i64>, last_used: Option<i64>, kind: ProgramKind, removal: RemovalWay }`, `ProgramKind { Program, StoreApp, Component }`, `RemovalWay { Own, System, SettingsOnly }`, e `trait Programs: Send { fn list(&mut self, cancel: &AtomicBool) -> Result<Vec<Program>, HostError>; }` restituito da `Host::programs()`, vuoto per impostazione come `Host::suggester()`.
- **Decisioni** — `ProgramId` è opaco e comprende un'impronta della voce, per accorgersi se cambia. I nomi passano dalla stessa funzione che rende visibili i caratteri di controllo.

- [x] **Passo 1:** Scrivere i test `programs_sort_by_space_use_date_and_name`, con gli sconosciuti sempre in fondo, e `hidden_characters_in_a_program_name_are_shown`. Vederli fallire.
- [x] **Passo 2:** Implementare tipi, ordinamento e valore predefinito di `Host::programs()`. Test verdi anche su macOS.
- [x] **Passo 3:** Aggiornare il documento di progetto con le tre differenze di questo piano. Commit `Describe installed programs`.

### Task 1.2: Leggere i programmi da Windows

- **File** — Nuovo `crates/unhoard-win/src/programs.rs` con `programs/registry.rs`, `programs/command.rs`, `programs/store_apps.rs`. `Key` e `each_subkey` passano da `act/places/system.rs` al nuovo `registry.rs`.
- **Produce** — `parse_command(text: &OsStr, exists: &dyn Fn(&Path) -> bool) -> Option<UninstallCommand>` con `UninstallCommand { Msi(GUID), File { path, arguments }, Address(String) }`.
- **Decisioni** — Registro di tutti gli utenti, a 64 e 32 bit, e dell'utente corrente. Per MSI si usa sempre `msiexec /x` con il codice del prodotto. Senza virgolette si provano i tagli a ogni spazio: vale solo se un unico file esiste. Sono ammessi solo gli indirizzi `steam://uninstall/` seguiti da un numero. Le app dello Store si leggono con `PackageManager.FindPackagesByUserSecurityId` per l'utente corrente.

- [x] **Passo 1:** Scrivere i test di `parse_command`: con e senza virgolette, `an_ambiguous_command_is_not_run`, `msiexec /I{…}` che diventa rimozione, indirizzo ammesso e indirizzo rifiutato, testo vuoto.
- [x] **Passo 2:** Scrivere i test dell'elenco su un registro finto: doppioni tra viste a 64 e 32 bit, `SystemComponent`, `ParentKeyName`, voce senza comando, valore di tipo sbagliato che non ferma gli altri.
- [x] **Passo 3:** Implementare. Test verdi.
- [x] **Passo 4:** Confrontare sul PC di sviluppo il numero di voci con le Impostazioni di Windows, in sola lettura, e spiegare ogni differenza. Nel repository solo i conteggi. Commit `Read the installed programs`.

### Task 1.3: Cartella e spazio occupato

- **File** — `crates/unhoard-app/src/programs/size.rs`, `crates/unhoard-win/src/programs/folder.rs`.
- **Produce** — `Space { Measured(u64), Declared(u64), Unknown }` e `measure(programs: &[Program], tree: &Tree) -> Vec<Space>`.
- **Decisioni** — La cartella è quella dichiarata, altrimenti quella dell'icona o del disinstallatore, mai dentro `Windows`, `Package Cache` o le cartelle comuni degli installatori. Lo spazio è quello allocato nell'albero già analizzato, senza rileggere il disco. Un programma su un disco non analizzato mostra la dimensione dichiarata.

- [x] **Passo 1:** Scrivere i test `a_folder_too_general_is_not_measured`, `a_shared_folder_belongs_to_nobody`, `a_program_on_another_drive_keeps_its_declared_size` e quello di una cartella che non esiste più.
- [x] **Passo 2:** Implementare. Test verdi, anche su macOS per la parte comune. Commit `Measure the installed programs`.

### Task 1.4: Ultimo uso

- **File** — `crates/unhoard-win/src/programs/last_use.rs`.
- **Decisioni** — Vale la data più recente tra tre tracce: `UserAssist` dell'utente (programmi, collegamenti del menu Start e app dello Store), `BAM` e nomi dei file di `Prefetch`, queste ultime due solo se leggibili. Un file di `Prefetch` conta solo se il nome appartiene a un unico programma. Disinstallatori, aggiornamenti e segnalatori di errori non contano come uso. Una data nel futuro si scarta. Una precedente all'installazione si tiene: molti programmi scrivono lì il giorno dell'ultimo aggiornamento.

- [x] **Passo 1:** Scrivere i test su dati campione costruiti a mano: record `UserAssist` valido, troppo corto e con data zero; collegamento risolto; nome di `Prefetch` condiviso da due programmi; data futura; traccia illeggibile, che dà "non rilevato" e non un errore.
- [x] **Passo 2:** Implementare. Test verdi.
- [x] **Passo 3:** Contare sul PC di sviluppo quanti programmi hanno ora una data, contro i 20 su 82 della misura iniziale, e annotarlo in `docs/programs-decisions.md`. Commit `Tell when a program was last used`.

### Task 1.5: Programmi poco usati

- **File** — `crates/unhoard-app/src/programs/advice.rs`.
- **Produce** — `little_used(program: &Program, space: Space, thresholds, now: i64) -> bool`.
- **Decisioni** — Almeno 500 MB e ultimo uso rilevato da almeno 90 giorni. Le soglie sono un parametro: entrano nelle impostazioni con la Task 3.4, quando la scheda le usa. Mai un componente, mai Unhoard, che risulta in uso adesso.

- [x] **Passo 1:** Scrivere i test ai bordi: 499 e 500 MB, 89 e 90 giorni, uso non rilevato, componente, dimensione solo dichiarata (ammessa, con l'etichetta).
- [x] **Passo 2:** Implementare. Commit `Point out the programs used little`.

### Task 1.6: `unhoard programs`

- **File** — Nuovo `crates/unhoard/src/cli/programs.rs`, `args.rs`, `words.rs`, README.
- **Produce** — `unhoard programs [--json] [--top N] [--components] [--little-used]`. JSON con `format: 1`.
- **Decisioni** — Senza un'analisi, la dimensione è misurata sulle sole cartelle dei programmi, con avanzamento e annullamento. "declared", "unknown" e "not detected" sono scritti per esteso.

- [x] **Passo 1:** Scrivere i test di argomenti, tabella, JSON e codici di uscita su un elenco finto.
- [x] **Passo 2:** Implementare. Le suite `cli` e `console` restano verdi senza cambiare gli altri comandi.
- [x] **Passo 3:** Provare il comando sul PC di sviluppo. Commit `List the installed programs from the command line`.

## Fase 2 — Disinstallare

Alla fine `unhoard programs uninstall <nome>` funziona.

### Task 2.1: Avviare il disinstallatore

- **File** — `crates/unhoard-win/src/programs/start.rs`, `crates/unhoard-actions/src/plan.rs`, `journal.rs`.
- **Produce** — `Programs::start(&mut self, id: &ProgramId) -> Result<Started, UninstallError>` con `UninstallError { Missing, Changed, Unsupported, NoDesktop, Refused, System(String) }`, e `Action::Uninstall` nel registro delle operazioni.
- **Decisioni** — Prima di avviare si rilegge la voce: se è cambiata ci si ferma. Il comando è affidato a Esplora file (`IShellDispatch2.ShellExecute`), che lo avvia con i diritti dell'utente. Se Esplora file non è in esecuzione non si avvia nulla: mai ripiegare sui diritti di amministratore. Le righe già presenti nel registro delle operazioni restano leggibili.

- [x] **Passo 1:** Prova breve, da buttare, in un job GitHub: da un processo amministratore avviare un eseguibile del test tramite Esplora file e verificare che abbia diritti normali. Se sul job manca Esplora file, farla a mano sul PC con un eseguibile innocuo. Se non funziona, fermarsi e tornare dall'utente.
- [x] **Passo 2:** Scrivere i test `a_changed_entry_is_not_uninstalled`, `no_desktop_starts_nothing` e quello del registro con una riga `uninstall` tra righe vecchie.
- [x] **Passo 3:** Implementare. Commit `Start the uninstaller of a program`.

### Task 2.2: Seguire la disinstallazione

- **File** — `crates/unhoard-app/src/programs/uninstall.rs`, `crates/unhoard-win/src/programs/watch.rs`.
- **Produce** — `Programs::wait(&mut self, id, stop) -> Waited` con `Waited { Gone, StillThere, Failed(String), Unknown }`.
- **Decisioni** — Si guarda la voce due volte al secondo: costa nulla e non perde eventi. È scomparsa se manca per tre secondi, così un aggiornamento che la riscrive non conta. Non c'è un tempo massimo: l'utente ha `Controlla adesso` e `Smetti di aspettare`. Smettere non chiude il disinstallatore. Se la voce c'è ancora, l'esito è "ancora installato", non un errore.

- [x] **Passo 1:** Scrivere i test della sequenza su un sistema finto, compresi `a_cancelled_uninstall_keeps_the_program` e una voce che sparisce e ricompare, come in un aggiornamento.
- [x] **Passo 2:** Implementare.
- [x] **Passo 3:** Aggiungere al workflow `virtual-disk.yml` il job `only=programs`: registra un programma finto per l'utente e uno per tutti, con un disinstallatore costruito dal test, e prova fine, annullamento e copia di sé che prosegue. Commit `Follow an uninstall to its end`.

### Task 2.3: App dello Store

- **File** — `crates/unhoard-win/src/programs/store_apps.rs`.
- **Decisioni** — `PackageManager.RemovePackageAsync` solo per l'utente corrente, con avanzamento. La conferma è di Unhoard e dice che anche i dati dell'app vengono eliminati, senza Cestino. Mai app firmate come parte di Windows.

- [x] **Passo 1:** Scrivere i test dei casi rifiutati: framework, non rimovibile, parte di Windows, pacchetto cambiato.
- [x] **Passo 2:** Implementare. Provare la rimozione nel job `only=programs` con un pacchetto creato dal test, se il job lo permette. Altrimenti annotare che resta alla prova con l'utente. Commit `Remove Store apps`.

### Task 2.4: Cartelle rimaste

- **File** — `crates/unhoard-app/src/programs/leftovers.rs`.
- **Produce** — `leftovers(program, others, data_folders, find) -> Vec<String>`, con `find` che cerca sul disco (riga di comando) o nell'analisi (finestra).
- **Decisioni** — Solo dopo `Gone` e dopo un aggiornamento dell'analisi. Si propongono la cartella di installazione, se era solo sua, e le cartelle direttamente in `AppData\Local`, `LocalLow` e `Roaming` con lo stesso nome completo del programma. Mai la cartella dell'editore. Nulla è selezionato in partenza. Vanno nel Cestino con `Rivedi e libera` e le protezioni di sempre.

- [x] **Passo 1:** Scrivere i test: nome uguale con maiuscole diverse, nome solo simile, cartella dell'editore, cartella condivisa con un altro programma, collegamento verso un'altra cartella.
- [x] **Passo 2:** Verificare con un test che le protezioni lascino passare la cartella in `Program Files` solo quando nessun programma registrato la usa più.
- [x] **Passo 3:** Implementare. Commit `Propose what an uninstall leaves behind`.

### Task 2.5: `unhoard programs uninstall`

- **File** — `crates/unhoard/src/cli/programs.rs`, README.
- **Decisioni** — Nome completo. Se più programmi lo hanno, si elencano con la versione e si chiede quale. Serve sempre un terminale in cui rispondere: niente `--yes`. Prima della conferma si mostrano editore, spazio, ultimo uso e l'avviso di salvare dati e salvataggi dei giochi. Alla fine si elencano le cartelle rimaste con il comando `unhoard delete` da usare. Codici: `0` rimosso, `3` ancora installato, `4` annullato.

- [x] **Passo 1:** Scrivere i test di conferma, nome ambiguo, assenza di terminale e codici di uscita su un sistema finto.
- [x] **Passo 2:** Implementare. Suite `cli` e `console` verdi. Commit `Uninstall a program from the command line`.
- [ ] **Passo 3:** Far provare all'utente `unhoard programs` e la disinstallazione di un programma scelto da lui.

## Fase 3 — Scheda Programmi

Alla fine la quinta scheda è completa.

```
+----------------------------------------------------------------------------+
| (Cartelle | Mappa | Suggerimenti | Duplicati | [Programmi])                |
+----------------------------------------------------------------------------+
| Nome                    Editore        Spazio        Ultimo uso  Installato|
| Poco usati · 2 programmi · 14,2 GiB                                        |
|   Paper Atelier         Kite Works     12,0 GiB      03/06/2026  11/2025   |
|   Lantern Viewer        Kite Works      2,2 GiB      20/08/2026  02/2026   |
| Tutti gli altri                                                            |
|   Harbour Studio        North Pier      8,1 GiB      non rilevato  —       |
|   Weather Kites         —       dichiarati 900 MiB   ieri        05/2026   |
+----------------------------------------------------------------------------+
| Paper Atelier · 12,0 GiB · usato l'ultima volta il 03/06/2026              |
| [Apri la cartella]                                         [Disinstalla…]  |
+----------------------------------------------------------------------------+
```

### Task 3.1: Elenco nel motore della finestra

- **File** — `crates/unhoard-app/src/session.rs`, `worker.rs`, `programs/page.rs`.
- **Produce** — Comandi `ListPrograms`, `Uninstall`, `StopWaiting`, `DismissUninstall`; stato `ProgramsView { listing, programs, removal }`; `program_rows(programs, filter, soglie, adesso)` per ordine, ricerca e gruppi.
- **Decisioni** — La lettura avviene su un thread a parte, alla prima apertura della scheda e dopo ogni disinstallazione. Cambiare disco non perde un'attesa in corso. L'elenco arriva intero, perché sono poche centinaia di voci: niente pagine né identificatori, e ordine e ricerca sono immediati. Un solo thread lavora per volta, quindi non esistono risposte vecchie.

- [x] **Passo 1:** Scrivere i test: elenco fallito che lascia il precedente, guasto durante l'attesa, disco cambiato durante l'attesa, chiusura della finestra durante l'attesa.
- [x] **Passo 2:** Implementare. Commit `List the programs beside the scan`.

### Task 3.2: Disegno della scheda

- **File** — Nuovo `crates/unhoard-ui/src/programs.rs`, `side.rs`, `chrome.rs`, `input.rs`, `uia`. Testi in `crates/unhoard-app/src/text/programs.rs`.
- **Decisioni** — Stesso stile delle altre schede, con le icone di sistema. Nessuna casella. Il campo di ricerca filtra per nome ed editore. L'editore sta sotto il nome, senza una colonna propria. A finestra stretta restano nome e spazio, e l'ultimo uso passa sotto il nome. Cinque schede devono stare nella larghezza minima anche in italiano.

- [x] **Passo 1:** Scrivere i test di disposizione a larghezza minima, tastiera, ordinamento dalle intestazioni e nomi per il lettore di schermo.
- [x] **Passo 2:** Implementare. Guardare le immagini in chiaro, scuro e contrasto elevato, a 96 e 144 DPI. Commit `Show the programs in the window`.

### Task 3.3: Disinstallare dalla finestra

- **File** — `crates/unhoard-ui/src/programs.rs`, `model.rs`, esempio `window_fixture`.
- **Decisioni** — `Disinstalla…` apre una conferma dentro la scheda, al posto dell'elenco, con il pulsante sicuro predefinito. Durante l'attesa il resto della finestra si usa normalmente, tranne altre disinstallazioni e rimozioni. Alla fine: esito, spazio liberato, misurando di nuovo la cartella del programma, e, se ci sono, le cartelle rimaste con `Esamina i residui`, che aggiorna l'analisi e apre Rivedi e libera solo su di esse.
- **Demo** — Programmi inventati: uno che si disinstalla, uno annullato, uno senza comando utilizzabile, un'app dello Store, uno che lascia cartelle.

- [x] **Passo 1:** Scrivere i test del flusso sulla demo, con `0` accessi al registro e `0` programmi avviati.
- [x] **Passo 2:** Implementare e provare la demo dal vivo con mouse e sola tastiera. Commit `Uninstall a program from the window`.

### Task 3.4: Collegamenti con le altre schede

- **File** — `crates/unhoard-app/src/suggest.rs`, `crates/unhoard-ui/src/suggestions.rs`, `menus.rs`, `settings.rs`.
- **Decisioni** — In Suggerimenti, tra quelli da valutare, una sola riga `Programmi poco usati` con numero e spazio, senza casella, che apre la scheda. In Cartelle, il menu di una cartella di un programma ha `Mostra in Programmi`. Le due soglie entrano nelle impostazioni, e quelle salvate da versioni precedenti si leggono ancora.

- [x] **Passo 1:** Scrivere i test: la riga non entra nella selezione né nel totale da liberare, il menu trova il programma giusto e manca altrove.
- [x] **Passo 2:** Implementare. Commit `Lead to the programs from the other views`.

### Task 3.5: Verificare e provare con l'utente

- [x] **Passo 1:** Controlli del workspace, macOS, `virtual-disk.yml` completo e `release-check.yml`. Misurare lettura dell'elenco (obiettivo 2 s) e fotogramma (16,7 ms).
- [x] **Passo 2:** Aggiornare README e `docs/window-verification.md`.
- [ ] **Passo 3:** Provare con l'utente la demo, poi la disinstallazione vera di un programma scelto da lui, le cartelle rimaste e un'app dello Store.
