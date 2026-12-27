# Lavoro affidato all'agente su Mac: il cuore delle azioni

Per un agente Claude che lavora su un Mac. Il primo agente, su Windows, finisce la scansione e poi scrive la parte Windows delle azioni. Tu costruisci la parte che non dipende dal sistema: `crates/unhoard-actions`. Vi coordinate solo tramite questo repository.

**Limite:** non puoi provare nulla su Windows. Scrivi il codice comune e provalo sul Mac con un disco simulato. Non scrivere codice per Windows e non dichiarare verificato ciò che non hai potuto provare.

## Da leggere, in quest'ordine

1. Questo documento.
2. [Documento di progetto](../superpowers/specs/2026-12-27-unhoard-design.md): approvato dall'utente, è l'autorità. Per te contano le sezioni 1-3, 6, 8, 9 e 13.
3. `crates/unhoard-core/src/tree.rs`, `record.rs` e `scan.rs`: l'albero dei file da cui parti.
4. Documentazione pubblica di `unhoard-rules`, `unhoard-dupes` e `unhoard-archive`, e la descrizione della [PR 22](https://github.com/Franz-89/unhoard/pull/22): sono i crate che ti passano gli elementi o che si usano prima di eliminare.
5. [Lavoro del secondo agente](second-agent.md), sezioni "Confini" e "Come lavorare": valgono anche per te, con le differenze scritte sotto.

## Cosa costruire

Un solo crate nuovo, `crates/unhoard-actions`, senza interfaccia e senza chiamate al sistema. Tutto ciò che tocca il disco passa da un trait fornito da chi chiama.

### A. Protezioni

- **Riceve:** `Tree`, i nodi scelti e i luoghi protetti, come elenco di nodi con il tipo di protezione. I percorsi di Windows li fornirà il primo agente: qui non compaiono.
- **Tipi necessari:** tutto il contenuto bloccato; bloccata solo la radice; cartella di un programma registrato, che rimanda a `Disinstalla`; profilo di un altro utente; cartella sincronizzata, che dà un avviso; dati di Unhoard. Servono anche eccezioni esplicite dentro un luogo bloccato, per le voci previste dalle regole.
- **Restituisce:** per ogni nodo permesso, permesso con avviso o rifiutato, con il motivo come dato e non come testo.
- Scegliere una cartella che *contiene* un luogo protetto è rifiutato quanto scegliere il luogo stesso.
- Sempre rifiutati: la radice del volume e i nodi per cui `is_unplaced` è vero.
- In dubbio si rifiuta.

### B. Piano delle operazioni

- Da una selezione costruisce l'elenco per la schermata di revisione: azione per ogni elemento, spazio stimato, avvisi, rifiuti.
- Azioni: Cestino, eliminazione definitiva, zip con originali nel Cestino. Lascia il punto di aggancio per la compressione sul posto, senza segnaposto.
- Una cartella scelta comprende il suo contenuto: niente doppi elementi e niente spazio contato due volte.
- Un nome aggiuntivo (`EXTRA_NAME`) non libera spazio finché restano altri nomi fuori dalla selezione. Un collegamento conta per sé, mai per la destinazione.
- L'eliminazione definitiva non è mai scelta dal crate: arriva solo da una richiesta esplicita, con un tipo che rende impossibile chiederla per errore.

### C. Esecuzione

- Un trait `Platform`, definito da te, con il minimo necessario: stato attuale di un elemento, possibilità di metterlo nel Cestino, spostamento nel Cestino, eliminazione definitiva.
- **Controllo subito prima di agire, sempre dal disco e mai solo dall'albero:** l'elemento è lo stesso della scansione (identificativo del file, tipo, dimensione e data per i file). Una scansione salvata può essere vecchia o alterata. Se qualcosa non torna, l'elemento viene saltato e segnalato. Decidi e documenta cosa si controlla per una cartella, che può essere cambiata all'interno.
- Il trait deve permettere a chi lo implementa di controllare e agire sullo stesso elemento aperto, senza un intervallo in cui possa essere scambiato.
- **Elementi che non possono andare nel Cestino:** mai eliminati al loro posto. Si mettono da parte, gli altri proseguono, e alla fine sono elencati per una seconda scelta dell'utente.
- `Libera subito lo spazio`: elimina definitivamente solo gli elementi di *quella* operazione, riconosciuti con certezza nel Cestino. Il modo di riconoscerli arriva dal trait.
- File in uso: saltati e segnalati, mai forzati. Un errore su un elemento non ferma gli altri.
- Annullamento tra un elemento e l'altro; il risultato dice che cosa è stato fatto e che cosa no.
- Un controllo aggiuntivo fornito da chi chiama per singolo elemento: serve ai duplicati (`verify`) e agli zip (`check_unchanged`). Se fallisce, l'elemento viene saltato.
- Il risultato tiene separati "nel Cestino" e "liberato" e contiene ciò che serve per aggiornare l'albero.

### D. Registro delle operazioni

- Data, percorso, azione, dimensione ed esito di ogni elemento, in un file locale scelto da chi chiama.
- Si scrive *prima* di agire l'intenzione e *dopo* l'esito, così un'interruzione lascia traccia di ciò che era in corso.
- Percorsi conservati senza perdite, anche se non sono Unicode valido.
- Un'ultima riga incompleta o rovinata non impedisce di leggere le altre e viene segnalata. Dimensione massima del file, con eliminazione delle voci più vecchie.
- Se il registro non si può scrivere, l'operazione non parte.

## Prove obbligatorie

Tutte con un disco simulato, cioè un'implementazione di prova di `Platform`, più alcune su cartelle temporanee create dal test:
- elemento cambiato, sostituito, sparito o diventato un collegamento dopo la scansione;
- cartella che contiene un luogo protetto; eccezione dentro un luogo bloccato; radice; nodo senza posizione;
- selezione con cartella e suo contenuto, nomi aggiuntivi dentro e fuori dalla selezione;
- Cestino disattivato, elemento troppo grande, percorso troppo lungo: nessuna eliminazione definitiva;
- `Libera subito` non tocca ciò che era già nel Cestino;
- annullamento a metà, errore a metà, registro non scrivibile, registro troncato;
- un milione di nodi scelti: nessun costo quadratico e nessuna ricorsione sulla profondità.

## Confini

- File tuoi: `crates/unhoard-actions/`, `docs/plans/actions-core-plan.md`, la riga del crate in `Cargo.toml` alla radice, `Cargo.lock` e, se serve, `.github/workflows/parts-macos.yml`.
- **Non toccare:** `crates/unhoard-core`, `unhoard-win`, `unhoard`, `unhoard-rules`, `unhoard-dupes`, `unhoard-archive`, `xtask`, `docs/bench.md`, `docs/plans/scan-engine-plan.md` e gli altri workflow. Se ti serve qualcosa in `core`, apri una PR piccola a parte con titolo `Core: ...` e spiega perché.
- Il crate dipende da `unhoard-core`. Non dipende da `unhoard-win` né dagli altri crate: i loro controlli entrano da chi chiama.
- Dipendenze esterne solo se indispensabili, mantenute e con licenza compatibile con `MIT OR Apache-2.0`.

## Come lavorare

- Parti da `initial-development` aggiornato. Un ramo per ogni passo (A, B, C, D) con nome che inizia per `actions-` e una PR verso `initial-development`. Mai lavorare su `main`, `master` o `develop`, niente worktree e niente force push.
- Prima il piano in italiano, `docs/plans/actions-core-plan.md`, con passi `- [ ]` da spuntare appena verificati. Nell'ultima PR spostalo in `docs/plans/archivio/`.
- Prima il test, poi il codice. Codice, commenti e commit in inglese.
- Nessun `panic` su dati letti dal disco o dal registro, nessun errore perso in silenzio, nessuna rete.
- **Mai provare su dati veri:** i test creano le proprie cartelle temporanee e non usano il Cestino reale.
- Ogni PR è revisionata da un agente diverso da chi ha scritto. Prima del commit: `cargo fmt --all --check`, `cargo clippy -p unhoard-actions --all-targets -- -D warnings`, `cargo test -p unhoard-actions`, `cargo test -p unhoard-core`. La CI su Windows deve essere verde prima del merge.
- Il repository è pubblico: niente dati personali, percorsi dell'utente, nomi di file reali o segreti.
- Se una scelta cambia ciò che l'utente vedrà o può causare perdita di dati, e il progetto non la risolve, chiedi all'utente.

## Finito quando

- le quattro parti sono unite in `initial-development`, con le prove sopra verdi su macOS e nella CI Windows;
- la descrizione dell'ultima PR riporta funzioni pubbliche con un esempio breve, decisioni prese, cosa resta aperto e che cosa deve garantire l'implementazione Windows di `Platform`.

## Cosa farà poi il primo agente su Windows

- Implementare `Platform`: Cestino di Windows, riconoscimento degli elementi che Windows eliminerebbe senza avvisare, controllo e azione sullo stesso elemento aperto.
- Fornire i luoghi protetti reali: Windows, programmi, profili, dati di Unhoard, cartelle sincronizzate.
- Provare tutto su cartelle create dai test: Cestino disattivato, elementi oltre la quota, percorsi lunghi, file in uso, collegamenti.
