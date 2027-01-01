# Unhoard: documento di progetto

Data: 2026-12-27. Stato: approvato dall'utente, con la richiesta di un nome inglese e di uno strumento generico, incorporata qui.

Legenda: **[Utente]** = deciso dall'utente. **[Proposta]** = scelta di chi scrive, correggibile. Dove non è indicato, è una proposta.

## 1. Intento

Un programma che mostra cosa occupa il disco molto più in fretta di TreeSize, suggerisce cosa eliminare, comprimere o disinstallare e lo fa dopo una conferma. **[Utente]**

TreeSize mostra le dimensioni ma lascia all'utente il lavoro difficile: capire che cosa si può togliere senza danni. Il valore di Unhoard sta nella velocità dalla seconda apertura in poi e nei suggerimenti motivati.

Destinatari: chiunque usi un PC, per qualsiasi scopo: casa, ufficio, gioco, grafica e video, sviluppo. **[Utente]** Regole, soglie e testi non dipendono dal PC di chi lo costruisce. Il linguaggio è comprensibile a chi non è esperto; i dettagli tecnici si aprono a richiesta.

## 2. Obiettivi

| Obiettivo | Come si verifica |
|---|---|
| Prima scansione da amministratore vicina al limite del disco: al massimo 1,2 volte il tempo di lettura dell'indice dei file, e 10 s o meno sul banco di prova | Dall'avvio della scansione all'albero pronto in memoria, escluso il salvataggio. Banco di prova (sezione 4), lettura senza cache di Windows, 5 ripetizioni, mediana |
| Riapertura con dati aggiornati in 1 s o meno | Stessa misura, con il registro modifiche ancora valido |
| Più veloce di TreeSize Free, soprattutto alla riapertura | Confronto sullo stesso disco. WizTree è misurato come riferimento, batterlo alla prima scansione non è un requisito |
| Totali affidabili | Somma dello spazio allocato entro l'1% dello spazio usato dichiarato da Windows; la differenza è mostrata come "Spazio non attribuito" |
| Nessuna perdita di dati per errore | Regole della sezione 8, coperte da test |
| Adatto a PC diversi | Ambienti della sezione 4, compresi dischi meccanici, unità esterne e utenti senza privilegi |
| Interfaccia fluida con milioni di file | Scorrimento senza scatti; nessuna operazione su disco nel thread della finestra |
| Motore riutilizzabile su Mac | Il crate `core` compila per macOS a ogni modifica e supera lì i test (sezione 13) |

## 3. Cosa non fa

**Fuori dalla prima versione:** app Mac (progetto successivo, sezione 12), "cosa è cresciuto dall'ultima volta", lingue oltre a italiano e inglese, pulizia pianificata, dischi di rete ottimizzati.

**Da fare prima della pubblicazione, dopo la prima versione completa:** installer, aggiornamenti, firma digitale, pagina del progetto. Fino ad allora il programma è un solo eseguibile senza installazione.

**Non deve mai diventare:**
- un "pulitore" che esagera i numeri o spaventa per far cliccare;
- un programma che elimina qualcosa senza che l'utente abbia visto l'elenco;
- un pulitore del registro di Windows;
- un programma che invia dati: nessuna rete, telemetria o AI.

## 4. Ambienti e banco di prova

| Aspetto | Supporto |
|---|---|
| Windows | 10 (versione 1809 o successiva) e 11, x64 e ARM64 |
| Dischi interni | SSD e meccanici, uno o più volumi, anche con BitLocker sbloccato |
| File system | NTFS con scansione veloce; exFAT, FAT32, ReFS e Dev Drive con scansione per cartelle |
| Unità esterne e di rete | Scansione per cartelle, avviata solo su richiesta |
| Utenti | Amministratore e utente normale; PC condivisi da più persone |
| Dimensioni | Da poche migliaia a 10 milioni di file |

Su un PC condiviso, le cartelle degli altri utenti contano nelle dimensioni, ma non ricevono suggerimenti e non si possono eliminare.

**Banco di prova**, usato solo per misurare: Windows 10 Pro 19045, SSD SATA da 1 TB, un volume NTFS con un indice dei file (MFT) di 4,32 GB. A circa 500 MB/s la lettura completa richiede 8-9 s, con qualsiasi linguaggio. È il caso peggiore: saltando le parti non in uso può scendere. Su un PC comune l'indice è di solito più piccolo. Su un disco meccanico la stessa lettura è più lenta, ma resta sequenziale.

Fatti verificati di cui tenere conto:
- La dimensione dichiarata dai programmi può essere sbagliata (caso reale: 138 GB dichiarati, 111 misurati) e spesso manca.
- Il registro modifiche di Windows (USN journal) ha una dimensione limitata, 32 MB sul banco di prova: dopo molta attività le modifiche più vecchie vanno perse.

## 5. Approcci considerati

| | Pro | Contro |
|---|---|---|
| **A. Motore comune in Rust, interfaccia nativa per sistema** | Riusa le basi grafiche di RustTaskManager; schema già collaudato in Lanterna | Interfaccia scritta due volte |
| B. Un'unica interfaccia in Rust (Slint, egui) | Una sola interfaccia | Aspetto meno nativo, nessun riuso di RustTaskManager |
| C. Interfaccia web (Tauri) | Grafica rapida da realizzare | Più memoria, tabelle e mappe enormi più delicate |

**Scelta: A, prima Windows. [Utente]** Il linguaggio è Rust: il limite è il disco, serve controllo sulla memoria e il codice esistente è già in Rust.

## 6. Struttura

Nuovo repository `unhoard`, workspace Cargo:

| Crate | Contenuto | Dipende dal sistema |
|---|---|---|
| `unhoard-core` | Albero dei file, formato della scansione salvata, regole, suggerimenti, stima di compressione, creazione e verifica degli zip, piano delle operazioni, protezioni, registro | No |
| `unhoard-win` | Lettura di MFT e registro modifiche, scansione alternativa, Cestino, compressione sul posto, programmi installati, ultimo uso | Windows |
| `unhoard-app` | Logica della finestra comune a Windows e Mac: righe dell'albero, ordinamento, ricerca, selezione, calcolo della mappa, giro di domande dei suggerimenti, sequenza di revisione ed esecuzione, avanzamento, testi in italiano e inglese. **[Utente, 2026-12-30]** | No |
| `unhoard-ui` | Finestra Windows: solo disegno, tastiera, mouse, accessibilità e collegamento a `unhoard-app` | Windows |
| `unhoard` | Eseguibile `unhoard.exe`: riga di comando completa (sezione 11). La finestra usa le stesse funzioni | Windows |

- `core` definisce le interfacce che ogni sistema implementa: scansione, aggiornamento, Cestino, compressione sul posto, programmi, percorsi noti. Non contiene chiamate a Windows né separatori di percorso fissi.
- I nomi dei file si conservano senza perdite, anche se non sono testo Unicode valido.
- Da RustTaskManager si **copiano** le basi grafiche (disegno, vetro, griglia, tema, metriche, tooltip, accessibilità), adattandole. RustTaskManager non viene modificato e non si crea una libreria condivisa: si valuterà quando entrambi i programmi saranno stabili.
- Repository Git con lavoro sul ramo `initial-development`. **[Utente]** Repository GitHub pubblico, con i test di `core` su macOS solo quando cambia `core`.

## 7. Scansione

**Con privilegi di amministratore, su NTFS**
1. Si annota la posizione del registro modifiche *prima* di iniziare, così le modifiche fatte durante la scansione vengono recuperate dopo.
2. Si legge l'MFT in blocchi grandi direttamente dal volume, in sola lettura, saltando i blocchi senza record in uso. Un thread legge, gli altri interpretano.
3. Si costruisce l'albero in memoria, compatto. Obiettivo: 96 byte o meno per elemento, più i byte del nome.
4. Si salva la scansione in `%LOCALAPPDATA%\Unhoard`, leggibile solo dall'utente.

Casi da gestire: record estesi su più voci, file con più nomi (contati una volta), file sparsi e compressi, flussi alternativi, file piccoli contenuti nell'MFT, collegamenti e punti di giunzione (mai seguiti), segnaposto di OneDrive (spazio locale, non quello nel cloud).

**Riapertura:** si carica la scansione salvata e si legge dal registro quali file sono cambiati. Il registro non contiene le dimensioni, quindi si rilegge il record di ciascuno di quei file. I file tenuti aperti a lungo (log, `pagefile.sys`, dischi di Docker) possono non comparire nel registro: i più grandi vengono ricontrollati a ogni aggiornamento. Se il volume o il registro sono cambiati, o le modifiche più vecchie sono già state scartate, si rifà la scansione completa e l'interfaccia dice perché. Ingrandire il registro modifiche è un'opzione nelle impostazioni, mai automatica, con spiegazione e conferma.

**Senza privilegi o su altri file system:** scansione parallela delle cartelle, più lenta. L'interfaccia lo segnala e propone `Riavvia come amministratore`. Le cartelle non leggibili sono contate e dichiarate.

**Privilegi:** il programma parte senza privilegi e chiede subito a Windows di riavviarsi come amministratore. Se l'utente rifiuta, il processo già aperto continua in modalità limitata. In entrambi i casi resta un solo processo.

**Scelta del disco:** all'apertura si mostrano i volumi con spazio usato e libero; si può scegliere anche una singola cartella. Ogni volume ha la propria scansione salvata. Sui dischi meccanici la scansione per cartelle usa pochi thread, per non rallentarli.

**Dimensioni:** ordinamento e recupero usano lo spazio *allocato* su disco; quella logica è una colonna aggiuntiva.

**Rischio principale:** i tempi. La prima fase del piano realizza solo la scansione dal comando `unhoard scan` e la misura. Se l'obiettivo dei 10 s non si raggiunge, si torna dall'utente prima di costruire l'interfaccia.

## 8. Azioni e protezioni

Ogni azione segue lo stesso percorso: selezione → **Rivedi e libera** (elenco completo, azione per ogni elemento, spazio stimato) → conferma → esecuzione con avanzamento e annullamento → risultato con gli errori.

**Elimina**
- Va sempre nel Cestino. Lo spazio si libera solo svuotandolo: l'interfaccia mostra separatamente "nel Cestino" e "liberato".
- A fine operazione, `Libera subito lo spazio` elimina definitivamente solo gli elementi di quell'operazione, con una seconda conferma che dice che non si può annullare.
- Alcuni elementi non possono andare nel Cestino: troppo grandi, percorsi troppo lunghi (frequenti in `node_modules`) o Cestino disattivato. In questi casi Windows può eliminare definitivamente senza dirlo, quindi il programma controlla ogni elemento prima di procedere e blocca quel comportamento.
- **[Utente]** Questi elementi vengono messi da parte mentre gli altri proseguono. Alla fine sono elencati con la scelta se eliminarli definitivamente, con conferma separata, o lasciarli.

**Zip**
- Formato `.zip` standard, con supporto oltre 4 GB. L'archivio si crea accanto alla cartella con un nome provvisorio.
- Verifica: rilettura completa dell'archivio, confronto di elenco, dimensioni e checksum, controllo che gli originali non siano cambiati nel frattempo. Solo allora l'archivio prende il nome finale e gli originali vanno nel Cestino.
- Serve spazio libero per l'archivio: si controlla prima. Dopo un errore o un annullamento, l'archivio provvisorio viene rimosso e gli originali restano intatti.
- Escluse le cartelle con collegamenti, file con più nomi, file cifrati o segnaposto cloud: uno zip non li conserverebbe. Escluse anche quelle con flussi alternativi, tranne il contrassegno "scaricato da internet", che va perso senza danni. I permessi particolari non si conservano: la revisione lo dice.

**Comprimi sul posto**
- Usa la compressione trasparente di Windows per i programmi: i file restano utilizzabili e l'operazione è reversibile (`Decomprimi`).
- I file riscritti da un aggiornamento tornano normali. Per i giochi si avvisa che i caricamenti possono rallentare.

**Disinstalla:** vedi sezione 10.

**Protezioni, valide anche per le selezioni manuali**
- Bloccati: `C:\Windows` (tranne le voci previste dalle regole), file di sistema nella radice, radici di `Program Files`, `ProgramData`, `Users` e dei profili, cartelle interne del file system, dati di Unhoard.
- Subito prima di agire si ricontrolla sul disco che l'elemento sia lo stesso visto nella scansione. Se è cambiato, viene saltato e segnalato.
- Di un collegamento si elimina il collegamento, mai la destinazione.
- Per le cartelle sincronizzate si avvisa che l'eliminazione vale anche nel cloud. Lo stesso vale per le unità cloud che si presentano come dischi normali, per esempio Google Drive: vanno riconosciute e non ricevono suggerimenti.
- I file in uso vengono saltati e segnalati, mai forzati.
- Le cartelle dentro `Program Files` di un programma registrato rimandano a `Disinstalla`.

**Registro:** ogni operazione è annotata in locale con data, percorso, azione, dimensione ed esito, consultabile dal menu.

## 9. Suggerimenti

Regole fisse in `core`. Ogni suggerimento mostra **perché** è proposto, **cosa succede** se si accetta e **quanto** si recupera. Tre livelli:
- **Sicuri:** preselezionati.
- **Da valutare:** mai preselezionati.
- **Solo informazione:** spiega la pulizia corretta, senza pulsante di eliminazione.

Se non si riesce a controllare se un file temporaneo è in uso, perché la cartella è troppo grande o il tempo è finito, è proposto come "Da valutare" e il motivo lo dice.

Le soglie sono valori iniziali, modificabili nelle impostazioni.

**Per tutti**

| Regola | Condizione | Livello | Azione |
|---|---|---|---|
| File temporanei | Elemento al primo livello delle cartelle temporanee, nessun file modificato da 7 giorni, non in uso | Sicuro | Elimina |
| File temporanei recenti | Come sopra, ma da 1 a 7 giorni | Da valutare | Elimina |
| Cache dei browser | Solo la cache, mai cookie, password o cronologia; browser chiuso | Sicuro | Elimina |
| Miniature, cache grafiche, segnalazioni di errore | Dump e segnalazioni solo se più vecchi di 30 giorni | Sicuro | Elimina |
| Cache di altre app | App riconosciute (chat, musica, montaggio video, giochi), chiuse | Da valutare | Elimina |
| Programmi di installazione scaricati | `.exe`, `.msi`, `.iso` in Download da oltre 30 giorni | Da valutare | Elimina |
| Download vecchi | Altri file in Download fermi da 180 giorni, almeno 50 MB | Da valutare | Elimina |
| File grandi e fermi | Almeno 1 GB, fermi da 12 mesi, fuori dalle cartelle dei programmi | Da valutare | Sceglie l'utente |
| Backup di telefoni | Riconosciuti, con dispositivo e data | Da valutare | Elimina |
| Cestino | Contenuto presente | Da valutare | Svuota (definitivo) |
| Cartelle ferme | Ferme da 12 mesi, almeno 100 MB, risparmio stimato di almeno il 30% | Da valutare | Zip |
| Programmi e giochi | Almeno 1 GB, risparmio stimato di almeno il 15% | Da valutare | Comprimi sul posto |
| Programmi poco usati | Sezione 10 | Da valutare | Disinstalla |
| File di sistema grandi | Memoria virtuale, ibernazione, componenti e aggiornamenti di Windows, versione precedente di Windows | Informazione | Spiegazione e strumento di Windows |

**Per chi sviluppa** (il gruppo compare solo se si trova qualcosa)

| Regola | Condizione | Livello | Azione |
|---|---|---|---|
| File rigenerabili dei progetti | Cartelle di compilazione e dipendenze riconosciute dal file di progetto accanto (Rust, Node, .NET, Java, Python), non versionate in Git, progetto fermo da 30 giorni | Sicuro | Elimina |
| Come sopra, progetto attivo o dipendenze non fissate da un file di lock | | Da valutare | Elimina |
| Cache dei gestori di pacchetti | Solo le parti riscaricabili | Da valutare | Elimina |
| Docker, WSL, macchine virtuali | Dischi virtuali grandi | Informazione | Comando corretto da copiare |

- Le regole sono una tabella separata dal motore: aggiungerne una per una nuova app non richiede di modificarlo.
- Il risparmio si stima comprimendo campioni dei file reali. Foto, video e archivi danno risparmio basso e quindi non vengono proposti.
- Una cartella è "ferma" se lo sono tutti i suoi file, esclusi quelli rigenerabili.
- Lo stesso spazio non è mai contato due volte. In un progetto fermo si propone prima di togliere i file rigenerabili e poi lo zip di ciò che resta.
- `Ignora sempre` esclude un elemento o una cartella dai suggerimenti futuri.

### File duplicati

Richiesti dall'utente, che ha escluso i file di sistema. **[Utente]** I dettagli sono proposte.

- **Avvio:** solo su richiesta, perché bisogna leggere il contenuto dei file. Si può limitare a una cartella, annullare e riprendere.
- **Dove cerca:** nei file personali. Esclusi Windows, cartelle dei programmi e dei giochi, dati delle app, file nascosti o di sistema, cartelle rigenerabili e `.git`, cartelle di altri utenti. Lì le copie identiche sono normali e toglierle romperebbe qualcosa.
- **File nel cloud:** quelli non presenti sul disco sono esclusi, perché leggerli li scaricherebbe.
- **Come li riconosce:** stessa dimensione, poi stesso inizio e stessa fine, infine stesso contenuto completo tramite impronta a 256 bit. Nome e data non contano. I nomi aggiuntivi dello stesso file non sono duplicati, perché non occupano spazio.
- **Soglia:** da 1 MB in su, modificabile.
- **Cartelle identiche:** se due cartelle hanno lo stesso contenuto, compaiono come un solo gruppo invece di migliaia di file.
- **Dischi diversi:** il confronto resta nello stesso volume. **[Utente]** Il confronto tra dischi diversi non serve.
- **Scelta:** livello "Da valutare", nulla è preselezionato. `Seleziona le copie` propone quale tenere, preferendo quella fuori da Download, Desktop e cartelle temporanee e poi la più vecchia, e ne spiega il motivo.
- **Protezione:** almeno una copia per gruppo resta sempre; non si possono selezionare tutte. Subito prima di eliminare si verifica di nuovo che la copia da tenere esista e sia identica.
- **Impronte:** si conservano in locale e si ricalcolano solo per i file cambiati.

## 10. Programmi da disinstallare

Richiesto dall'utente. **[Utente]** I dettagli sono proposte.

- **Elenco:** programmi registrati in Windows e app dello Store. Componenti di sistema, driver e librerie condivise (Visual C++, .NET e simili) sono visibili solo con un filtro e mai suggeriti.
- **Dimensione:** misurata sulla cartella di installazione. Se manca o è troppo generica, si usa quella dichiarata con l'etichetta "dichiarata"; se manca anche quella, "sconosciuta".
- **Ultimo uso:** ricavato dalle tracce di Windows, quindi indicativo. In assenza di dati si scrive "non rilevato", mai "mai usato".
- **Suggerito se:** almeno 500 MB e ultimo uso rilevato da almeno 90 giorni **[Utente, 2027-01-01]**. Senza una traccia d'uso il programma resta in elenco e non viene mai suggerito: in una misura su un PC reale solo 20 programmi su 82 ne avevano una.
- **Esecuzione:** si avvia il disinstallatore del programma, con le sue finestre, uno alla volta e con i diritti normali dell'utente, anche se Unhoard è amministratore **[Utente, 2027-01-01]**. Se gli servono più diritti, li chiede lui a Windows. Le app dello Store non ne hanno uno: le rimuove Unhoard tramite Windows, con conferma e avanzamento propri. Poi si controlla che il programma non sia più registrato: la fine del processo non basta, perché molti disinstallatori avviano una copia di sé e terminano subito.
- **Residui:** la cartella di installazione rimasta e le cartelle in `AppData` con corrispondenza esatta del nome sono proposte come "Da valutare" e vanno nel Cestino. Il registro di Windows non si tocca.
- **Giochi:** prima di procedere, avviso di controllare i salvataggi.

## 11. Interfaccia Windows

Moderna come quella di RustTaskManager **[Utente]**: stessi colori, metriche, vetro, tema chiaro e scuro, colore di Windows, contrasto elevato, DPI per monitor, uso completo da tastiera e lettori di schermo. Il riferimento è `RustTaskManager/docs/ui-design.md`. Testi in italiano e inglese, secondo la lingua di Windows, raccolti in un solo punto per aggiungerne altre.

```
+--------------------------------------------------------------------------+
| [C: v]  (Cartelle|Mappa|Suggerimenti|Duplicati|Programmi) [Cerca] [...] |
+--------------------------------------------------------------------------+
| Nome                         Dimensione    %      File      Modificato   |
| [ ] v Games                     164 GB   ####       ...     12/12/2026   |
| [ ]     > Un gioco              111 GB   ###        ...     ...          |
| [ ] > Users                      62 GB   ##     298.327     26/12/2026   |
| [x] > ...                                                                |
+--------------------------------------------------------------------------+
| 664 GB usati · aggiornato ora     Selezionati: 12 GB  [Rivedi e libera]  |
+--------------------------------------------------------------------------+
```

- **Cartelle:** albero ordinabile, con percentuale rispetto al totale analizzato, uguale per tutte le righe. Menu contestuale: apri in Esplora file, copia percorso, elimina, zip, comprimi sul posto, ignora.
- **Mappa:** rettangoli proporzionali allo spazio, colorati per tipo di file; clic per vedere i dettagli, casella, `Spazio` o `Ctrl+clic` per selezionare, doppio clic per entrare **[Utente, 2027-01-01]**. La selezione è la stessa di Cartelle.
- **Suggerimenti:** gruppi per livello, con motivo, spazio e casella.
- **Duplicati:** gruppi ordinati per spazio recuperabile, con percorsi, date e anteprima per le immagini.
- **Programmi:** tabella con dimensione, ultimo uso, data di installazione e `Disinstalla`. Qui non si usano le caselle: si procede uno alla volta.
- La selezione è unica tra le viste, tranne Programmi. Selezionare una cartella include il contenuto, contato una volta sola.
- Durante la prima scansione si vede l'avanzamento; le viste si riempiono alla fine.
- `Aggiorna` (F5) applica le modifiche del registro; avviene anche al ritorno sulla finestra e dopo ogni operazione.

### Logica comune e tappe

**[Utente, 2026-12-30]** Ci si concentra su Windows; la versione Mac viene dopo, ma il codice va scritto perché riusare la parte in Rust sia facile.

- **Dove sta la logica.** Tre strade considerate: dentro la finestra Windows (più rapida ora, da riscrivere sul Mac); in un crate comune senza codice di sistema (un po' più di lavoro ora); un'unica interfaccia in Rust per tutti (già esclusa nella sezione 5). **Scelta: il crate comune `unhoard-app`. [Utente]**
- `unhoard-app` non contiene chiamate a Windows: ciò che dipende dal sistema passa da interfacce che ogni piattaforma implementa. La CI lo compila e lo prova anche su macOS quando cambia.
- La logica oggi dentro la riga di comando che serve anche alla finestra si sposta lì, senza copie. I comandi mantengono testi, JSON e codici di uscita che hanno.
- Le API sono pensate per poter passare da UniFFI: dati semplici e azioni, nessun riferimento all'albero esposto alla grafica oltre alle righe visibili.
- **Tappe, ognuna provata con l'utente [Utente]:** 1. scelta del disco, scansione e Cartelle in sola lettura; 2. selezione, `Rivedi e libera`, Cestino e zip; 3. Suggerimenti; 4. Duplicati; 5. Mappa e impostazioni. Poi Programmi e compressione sul posto; fino ad allora la scheda Programmi non compare.

### Riga di comando

Unhoard si usa anche solo da terminale, senza finestra. **[Utente, 2026-12-28]** I dettagli sono proposte.

| Comando | Cosa fa |
|---|---|
| `unhoard volumes` | Elenca i dischi con spazio usato e libero (esiste già) |
| `unhoard scan <disco o cartella>` | Analizza e mostra gli elementi più grandi (esiste già) |
| `unhoard suggest <disco o cartella>` | Mostra i suggerimenti della sezione 9, con motivo e spazio |
| `unhoard duplicates <disco o cartella>` | Mostra i gruppi di file duplicati |
| `unhoard delete <percorsi>` | Sposta nel Cestino gli elementi indicati |
| `unhoard zip <percorsi>` | Crea e verifica lo zip, poi sposta gli originali nel Cestino |
| `unhoard log` | Mostra il registro delle operazioni |

- `unhoard programs` e `unhoard compress` si aggiungono insieme alle parti corrispondenti (sezioni 10 e 8).
- **Stesse regole della finestra:** protezioni, controlli prima di agire e registro della sezione 8 sono le stesse funzioni, non una copia. Nessuna opzione le disattiva.
- **Conferma:** `delete` e `zip` mostrano sempre l'elenco completo con lo spazio stimato e chiedono conferma. `--dry-run` si ferma all'elenco.
- **Negli script:** senza un terminale a cui rispondere non si fa nulla, salvo `--yes`. Vale solo per percorsi scritti uno per uno, senza caratteri jolly interpretati da Unhoard, e solo verso il Cestino. Non esiste un comando che esegue tutti i suggerimenti.
- **Eliminazione definitiva**, per ciò che il Cestino non accetta o per liberare subito lo spazio: solo da un terminale in cui si può rispondere, con una seconda conferma da scrivere per esteso. `--yes` non basta mai.
- **Duplicati:** `delete` ricontrolla che resti almeno una copia uguale solo se l'elemento viene scelto dai gruppi appena mostrati (`unhoard duplicates --delete`, che chiede quale copia tenere).
- **Risultati per altri programmi:** `--json` su ogni comando, con un numero di versione del formato. Dati su stdout, avvisi ed errori su stderr.
- **Codici di uscita:** 0 riuscito, 1 errore, 2 comando sbagliato, 3 riuscito solo in parte, 4 annullato o senza conferma.
- **Privilegi:** nessuna richiesta automatica. Senza amministratore il comando funziona in modalità limitata e lo dice.
- **Testi in inglese**, come le opzioni.
- **Due eseguibili:** Windows distingue i programmi da terminale da quelli con finestra. La finestra ha quindi un eseguibile suo, `unhoard-ui.exe`, accanto a `unhoard.exe`.

**Ordine dei lavori:** azioni su Windows (in corso) → riga di comando → finestra → programmi e compressione sul posto → pubblicazione → Mac. La riga di comando viene prima della finestra perché usa funzioni già pronte e le mette alla prova su casi veri prima che ci sia una grafica.

## 12. Versione Mac (dopo)

Progetto separato, con un proprio documento. Decisioni già prese: stesso `core`, app in Swift, collegamento con UniFFI come in Lanterna. **[Utente per lo schema]**

Differenze note, da approfondire allora: non esiste un indice equivalente all'MFT, quindi la prima scansione attraversa le cartelle ed è più lenta; gli aggiornamenti usano il registro eventi del sistema; serve l'autorizzazione di accesso completo al disco; la disinstallazione sposta l'app nel Cestino e propone i residui in `Library`; le regole hanno percorsi propri.

## 13. Verifica

- **`core`:** test automatici per albero, regole, conteggi, protezioni e zip su Windows. Controllo di compilazione per macOS in locale; test su macOS tramite GitHub.
- **Lettura NTFS:** test su record campione, inclusi quelli danneggiati, e confronto con la scansione per cartelle su un disco virtuale di prova.
- **Ambienti:** NTFS, exFAT e ReFS su dischi virtuali creati nella CI, mai sul PC di qualcuno; utente senza privilegi; Windows 11 e disco meccanico a mano prima della pubblicazione.
- **Azioni:** solo su cartelle create dai test. Mai sui dati reali dell'utente.
- **Riga di comando:** senza terminale e senza `--yes` non cambia nulla; `--yes` non elimina mai definitivamente; formato JSON e codici di uscita coperti da test.
- **Cestino:** elemento oltre la quota, percorso lungo, Cestino disattivato: nessuna eliminazione definitiva senza conferma.
- **Duplicati:** stessa dimensione ma contenuto diverso, copia modificata dopo la ricerca, tentativo di eliminare tutte le copie, nomi multipli dello stesso file, segnaposto cloud mai letti.
- **Interruzioni:** zip annullato, disco pieno, file in uso, file cambiato dopo la scansione.
- **Prestazioni:** misure della sezione 2, ripetute a ogni versione.
- **A mano, con l'utente:** disinstallazione di un programma vero, richiesta di elevazione, aspetto.

## 14. Lasciato a chi costruisce

Formato interno dell'albero e del file salvato, dimensione dei blocchi e numero di thread, librerie per zip e compressione, algoritmo della mappa, livello della compressione sul posto, suddivisione dei moduli, testi esatti, icone.
