# Riga di comando: piano di implementazione

> **Per chi esegue:** sotto-skill richiesta: superpowers:subagent-driven-development, un task alla volta. Ogni passo da fare è una casella.

- **Obiettivo:** tutto ciò che il motore sa fare oggi si usa da un terminale: suggerimenti, duplicati, Cestino, zip, registro.
- **Architettura:** `crates/unhoard` legge gli argomenti, chiede, mostra. Le decisioni restano dove sono: `unhoard-actions`, `unhoard-rules`, `unhoard-dupes`, `unhoard-win`. Ciò che servirà anche alla finestra (trovare un percorso nell'albero, i fatti per i suggerimenti, le impronte salvate) va in `unhoard-win`, non nel programma.
- **Stack:** Rust 2024, `serde_json`, `lexopt` per gli argomenti (piccola, senza dipendenze, accetta nomi non Unicode).
- **Spec:** [documento di progetto](../../superpowers/specs/2026-12-27-unhoard-design.md), sezione 11 "Riga di comando", con le sezioni 8 e 9. Come si agisce: documentazione di `operate`, `free`, `Operated::review_again` e `delete_for_good`.

## Vincoli globali

- Valgono i vincoli del [piano delle azioni](actions-windows-plan.md): in dubbio si rifiuta, prove solo su cartelle temporanee, Cestino vero solo sui dischi virtuali di GitHub.
- Si agisce solo con `operate`, `free` e `delete_for_good`. Nessuna opzione disattiva una protezione.
- **stdout** solo risultati, **stderr** domande, avanzamento, avvisi, errori. I nomi che vengono dal disco passano sempre da `printable`.
- **Codici di uscita:** 0 riuscito, 1 errore, 2 comando sbagliato, 3 riuscito in parte, 4 annullato o senza conferma.
- **JSON:** sempre un oggetto con `"format": 1` e `"command"`. Vale anche per `volumes` e `scan`, che oggi non lo hanno: nulla è ancora pubblicato. Percorsi e numeri come in `scan --json` di oggi.
- Testi in inglese, frasi brevi, in un solo file (`words.rs`).

## Decisioni

- **Un albero per volume.** Per agire su dei percorsi si analizza la loro cartella comune più vicina; con i diritti di amministratore si usa l'indice del volume, come fa `scan`. Così gli elementi uno dentro l'altro si contano una volta e la conferma è una sola. Costo: senza amministratore, due elementi lontani tra loro fanno analizzare molto disco.
- **Un percorso scritto a mano** vale anche con maiuscole diverse o con il nome breve: si chiede a Windows il nome vero, che è quello mostrato prima della conferma. Un collegamento finale non si segue.
- **Caratteri jolly:** `*` e `?` in un percorso sono un errore (2), mai interpretati.
- **`--yes` è prudente:** se un percorso manca, è rifiutato dalle protezioni o ha un avviso (per esempio è sincronizzato nel cloud), non si tocca nulla. Con il terminale, invece, gli altri proseguono dopo la conferma.
- **`--permanently`** è l'unica via per eliminare per sempre: prima passa tutto dal Cestino, poi una domanda per liberare subito quello spazio e una per ciò che il Cestino non ha accettato, ognuna con il suo elenco. Si risponde scrivendo `delete forever`. Con `--yes`, o senza terminale, è un errore (2). Senza l'opzione, il risultato dice cosa è rimasto da parte e come procedere.
- **`suggest` non esegue nulla:** mostra percorsi da passare a `delete` e `zip`. Il Cestino da svuotare si spiega, non si svuota.
- **`duplicates --delete`** chiede gruppo per gruppo quale copia tenere; Invio salta il gruppo. Non accetta `--yes`. I gruppi dentro una cartella già proposta non si chiedono nello stesso giro.
- **Lasciati fuori:** `Ignora sempre` e le soglie modificabili (con le impostazioni della finestra), duplicati tra dischi diversi, `programs` e `compress`.

## Punti da sorvegliare

- Risposta incollata con più righe, o fine dell'input: non vale mai come sì (1.1).
- `C:\Users\Nome\cartella\` con la barra finale, `.`, percorsi relativi, `C:` da solo, `\\?\` (1.2).
- Lo stesso elemento scritto due volte, o una cartella e un file al suo interno: contato e chiesto una volta (2.2).
- Ctrl+C durante l'operazione: si ferma tra un elemento e l'altro, dice cosa è già stato fatto, esce con 4 (1.1, 2.2).
- Uscita chiusa da un altro programma (`| more`) dopo che si è iniziato ad agire: l'operazione finisce comunque e il registro è completo (2.2).

## Struttura dei file

| File | Responsabilità |
|---|---|
| `crates/unhoard/src/cli.rs` | Scelta del comando e codice di uscita |
| `crates/unhoard/src/cli/args.rs` | Argomenti e testo di aiuto |
| `crates/unhoard/src/cli/{volumes,scan,log,remove,duplicates,suggest}.rs` | Un comando ciascuno; `remove` serve `delete` e `zip` |
| `crates/unhoard/src/words.rs` | Tutte le parole: esiti, rifiuti, avvisi, regole |
| `crates/unhoard/src/show.rs` | Dimensioni, date, percorsi, involucro JSON |
| `crates/unhoard/src/terminal.rs` | Domande, avanzamento, Ctrl+C |
| `crates/unhoard-win/src/locate.rs` | Da percorsi scritti a mano a radici da analizzare e nodi |
| `crates/unhoard-win/src/facts.rs`, `facts/git.rs` | Fatti e risposte per i suggerimenti |
| `crates/unhoard-win/src/fingerprints.rs` | Impronte salvate per volume |

## Fase 1: basi

### Task 1.1: programma diviso, terminale e formato

**Produce:** `Talk` (`fn ask(&mut self, question: &str) -> Option<String>`, `fn is_interactive(&self) -> bool`), `Exit { Done, Failed, Usage, Partly, NotConfirmed }`, `show::{size, date, path, envelope}`.

- [x] **Passo 1:** test: ogni comando di oggi dà lo stesso testo di prima; `volumes --json` e `scan --json` hanno `format` e `command`; opzione sconosciuta esce con 2; una risposta senza fine riga, una con due righe già pronte e la fine dell'input danno `None`.
- [x] **Passo 2:** divisione di `cli.rs` nei file della tabella e argomenti con `lexopt`. `--` separa i percorsi dalle opzioni.
- [x] **Passo 3:** `Terminal` (spostato da `xtask/src/try_actions.rs`, che poi usa questo), avanzamento su stderr solo se è un terminale, Ctrl+C collegato a `Progress::cancel`: il secondo Ctrl+C non interrompe un'operazione a metà.

### Task 1.2: dal percorso all'elemento

**Produce:** `locate::roots(paths: &[PathBuf]) -> (Vec<Located>, Vec<(PathBuf, io::Error)>)`, con un `Located { root: PathBuf, items: Vec<PathBuf> }` per volume e a parte i percorsi non trovati; `locate::node(tree: &Tree, item: &Path) -> Option<NodeId>`, confronto byte per byte sul nome vero.

- [x] **Passo 1:** test su cartelle temporanee: maiuscole diverse, nome breve (saltato se il volume non ne crea), barra finale, relativo, `..`, collegamento finale e collegamento lungo la strada, percorso mancante, radice di un volume (rifiutata), due elementi in cartelle diverse, uno dentro l'altro, nome con surrogato spaiato.
- [x] **Passo 2:** implementazione. Il nome vero viene da un handle aperto senza seguire l'ultimo collegamento.

### Task 1.3: parole

- [x] **Passo 1:** `words.rs`: un testo per ogni variante di `Status`, `NoBin`, `Failure`, `Skip`, `Stop`, `Ending`, `Action`, `Refusal`, `NoZip`, `ItemWarning`, `Loss`, `KeepReason`, `NotBegun`, `RuleId`, `Level`. `match` senza `_`, così una variante nuova non compila senza il suo testo. `xtask` usa queste parole al posto delle sue.

## Fase 2: agire

### Task 2.1: `unhoard log`

- [x] **Passo 1:** test con un registro scritto a mano: voce completa, interrotta, `delete-from-bin`, righe danneggiate (avviso su stderr con il numero, uscita 0), registro assente (elenco vuoto).
- [x] **Passo 2:** `log [--top N] [--json]`: le più recenti per prime, 50 se non detto altro; data locale, azione, dimensione, esito, percorso.

### Task 2.2: `unhoard delete`

`delete <percorsi> [--dry-run] [--yes] [--permanently] [--json]`

La sequenza sta in una funzione che riceve `Talk` e un tratto `Engine` con le chiamate a `unhoard-win`, così i test provano ogni strada senza Cestino.

- [x] **Passo 1:** test della sequenza con `Engine` finto: elenco prima di ogni domanda; solo `yes` conferma, altro esce con 4 senza toccare nulla; senza terminale e senza `--yes` esce con 4; `--dry-run` non chiama mai `operate`; i casi di `--yes` e `--permanently` delle Decisioni; esito misto esce con 3; due volumi, una conferma, due operazioni; stdout chiuso a metà.
- [x] **Passo 2:** elenco: percorso, dimensione, numero di file, avvisi, elementi rifiutati con il motivo, totale "in the Recycle Bin" distinto da "freed".
- [x] **Passo 3:** esecuzione, risultato per elemento, `free` e `delete_for_good` dopo le loro domande. Le copie perse e gli avvisi della seconda revisione stanno nell'elenco che precede la domanda.
- [x] **Passo 4:** test del programma intero in `tests/cli.rs`, su cartelle temporanee, solo per le strade che non arrivano al Cestino.

### Task 2.3: `unhoard zip`

- [x] **Passo 1:** test: stima mostrata prima della conferma, cartella non adatta rifiutata con il motivo, nome dell'archivio nel risultato, originali nel Cestino, `--permanently` libera solo se l'archivio è ancora valido.
- [x] **Passo 2:** `zip` riusa la sequenza di `delete` con `Choice::Zip` e la stima di `unhoard_archive::{survey, estimate}`.

### Task 2.4: prova con il Cestino vero

- [x] **Passo 1:** test `#[ignore]` sul programma compilato, nel lavoro `bin` dei dischi virtuali: `delete --yes`, `zip --yes`, elemento che il Cestino rifiuta, `log` dopo ognuno. Tutti i dischi una volta alla fine della fase.

## Fase 3: duplicati

### Task 3.1: impronte salvate

**Produce:** `Fingerprints::for_user()`, `load(volume_id) -> Vec<Fingerprint>`, `save(volume_id, &[Fingerprint]) -> io::Result<()>`.

- [x] **Passo 1:** test: andata e ritorno, file tagliato o rovinato (vale come vuoto), scrittura interrotta (resta quello di prima), limite di 64 MiB.
- [x] **Passo 2:** un file per volume in `%LOCALAPPDATA%\Unhoard\fingerprints`, con versione e controllo, scritto come le scansioni salvate. Nessun percorso al suo interno.

### Task 3.2: `unhoard duplicates`

`duplicates <disco o cartella> [--min-size N] [--top N] [--delete] [--json]`

- [x] **Passo 1:** test: gruppi per spazio recuperabile, copia proposta con il motivo, file non letti contati, cartelle di sistema escluse; una cartella scelta dentro i dati delle app viene cercata, con un avviso; Ctrl+C salva le impronte e il giro dopo non rilegge.
- [x] **Passo 2:** ricerca con `DupeSource`; un lettore sui dischi rotanti, quattro sugli altri, da confermare misurando. In `unhoard-win`, una funzione pubblica che dà le cartelle di passaggio (Download, Desktop, temporanee).
- [x] **Passo 3:** test di `--delete`: Invio salta, numero fuori elenco richiede, gruppo interno non proposto, copia tenuta cambiata prima dell'azione (elemento lasciato e detto), `--yes` rifiutato.
- [x] **Passo 4:** `--delete` con la sequenza di 2.2 e i gruppi passati a `operate`.

## Fase 4: suggerimenti

### Task 4.1: fatti dal disco

**Produce:** `facts::Known::of(tree: &Tree, root: &Path, protected: &Protected, unreadable: &[NodeId]) -> io::Result<Known>`, da cui si ottiene `unhoard_rules::Facts`; `Known::answer(&self, tree: &Tree, question: &Question) -> Option<Answer>`.

- [x] **Passo 1:** cartelle note con i tipi di `unhoard-rules`, comprese temporanee e Cestino; programmi in esecuzione; volume che è un servizio cloud.
- [x] **Passo 2:** la scansione per cartelle dice quali non ha potuto leggere, non solo quante (`ScanOutcome`).
- [x] **Passo 3:** "in uso": ogni file si apre chiedendo il diritto di eliminarlo e condividendo tutto, così non si disturba mai un altro programma. Un errore diverso da "in uso" vale come nessuna risposta.
- [x] **Passo 4:** "in Git": si legge l'indice del repository senza avviare `git`, che potrebbe eseguire comandi scritti nel repository. Versioni 2, 3 e 4; un formato non riconosciuto vale come nessuna risposta. I file dell'indice sono dati non fidati: limiti e test su indici rovinati.
- [x] **Passo 5:** risparmio di uno zip con `estimate_without`; una cartella che non si può archiviare è `ZipRefused`.

### Task 4.2: `unhoard suggest`

`suggest <disco o cartella> [--json] [--top N]`

- [x] **Passo 1:** test: tre livelli separati, motivo e conseguenza per ogni regola, spazio delle informazioni mai sommato, `after` detto prima dello zip, nota quando il volume non è intero, nessun suggerimento su un'unità cloud, domande e risposte fino alla fine.
- [x] **Passo 2:** il comando. In fondo dice come agire: `unhoard delete <path>`, `unhoard zip <path>`.
- [x] **Passo 3:** prova in sola lettura su questo PC: tempi, e controllo che nulla di ciò che è "Safe" sia da tenere. Risultati senza nomi di file.

## Fase 5: chiusura

- [x] **Passo 1:** README e aiuto: i comandi con un esempio ciascuno, cosa cambia senza amministratore, il formato JSON in `docs/json.md`.
- [x] **Passo 2:** revisione finale su tutto il lavoro, correzioni, CI e tutti i dischi virtuali verdi.
- [x] **Passo 3:** prova con l'utente su cartelle create per la prova: `delete`, `zip`, `duplicates --delete`, `--permanently`.
- [x] **Passo 4:** decisioni prese durante i lavori in `docs/command-line-decisions.md`, piano spostato in `docs/plans/archivio/`.

## Ordine

- In parallelo dall'inizio: 1.1, 1.2, 3.1, 4.1. Poi 1.3 e 2.1; poi 2.2; poi 2.3, 3.2 e 4.2 insieme; infine 2.4 e la fase 5.
- Ogni task ha il suo ramo, la sua PR e la sua revisione, come nei piani precedenti.
