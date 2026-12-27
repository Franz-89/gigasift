# Lavoro affidato al secondo agente

Per un agente Claude che lavora su un altro PC. Il primo agente costruisce la scansione dei dischi Windows; tu costruisci tre parti indipendenti dal sistema operativo. Vi coordinate solo tramite questo repository.

## Da leggere, in quest'ordine

1. Questo documento.
2. [Documento di progetto](../superpowers/specs/2026-12-27-unhoard-design.md): è approvato dall'utente ed è l'autorità. Per te contano soprattutto le sezioni 1-3, 6, 8 (Zip e protezioni), 9 (suggerimenti e duplicati) e 13.
3. [Piano di scansione](../plans/archivio/scan-engine-plan.md): solo "Vincoli globali", per lo stile comune.
4. `crates/unhoard-core/src/tree.rs`, `record.rs` e `scan.rs`: l'albero dei file da cui parti.

## Cosa costruire

Un crate nuovo per parte. A e B sono indipendenti e possono procedere in parallelo; C viene dopo.

### A. Duplicati: `crates/unhoard-dupes`

La ricerca descritta in "File duplicati" (sezione 9 del progetto), senza interfaccia e senza eliminare nulla.

- **Riceve:** un `Tree`, le zone da escludere come elenco di nodi, la soglia minima (1 MB), un modo per leggere i file fornito da chi chiama, `Progress` per avanzamento e annullamento, le impronte già note.
- **Restituisce:** gruppi di file e di cartelle identici, spazio recuperabile, copia consigliata da tenere con il motivo, file non letti, impronte da conservare.
- **Fornisce inoltre:** una verifica da chiamare subito prima di eliminare, che confermi che la copia da tenere esiste ed è ancora identica.
- **Casi obbligatori:**
  - stessa dimensione e contenuto diverso, anche solo nel mezzo del file;
  - nomi aggiuntivi dello stesso file (`EXTRA_NAME`): non sono duplicati;
  - nodi `CLOUD`: mai aperti, perché la lettura li scaricherebbe;
  - nodi `LINK`, `SYSTEM`, `HIDDEN` e nodi per cui `is_unplaced` è vero: esclusi;
  - file modificato durante la lettura: scartato e segnalato;
  - cartelle identiche una dentro l'altra: si mostra solo il gruppo più esterno, contato una volta;
  - recuperabile calcolato sullo spazio allocato, non sulla dimensione logica.
- **Prestazioni:** letture parallele sugli SSD e quasi sequenziali sui dischi meccanici, a scelta di chi chiama. Memoria limitata anche con milioni di candidati.
- L'elenco dei percorsi di Windows da escludere lo fornirà il primo agente: qui basta riceverlo.

### B. Archivi: `crates/unhoard-archive`

La parte "Zip" della sezione 8, senza spostare gli originali nel Cestino.

- **Stima:** risparmio previsto comprimendo campioni dei file reali.
- **Creazione:** `.zip` standard con supporto oltre 4 GB, nome provvisorio accanto alla cartella, avanzamento e annullamento, controllo dello spazio libero prima di iniziare.
- **Verifica:** rilettura completa dell'archivio, confronto di elenco, dimensioni e checksum, controllo che gli originali non siano cambiati. Solo dopo l'archivio prende il nome finale, senza mai sovrascrivere un file esistente.
- **Rifiuti motivati:** cartelle con collegamenti, file con più nomi, file cifrati, segnaposto cloud. I fatti che dipendono dal sistema arrivano da chi chiama.
- **Casi obbligatori:** disco pieno, file in uso, file cambiato durante la compressione, annullamento, nomi non validi in Unicode (rifiuto esplicito, mai un nome alterato), percorsi oltre 260 caratteri, cartelle vuote, date. In ogni errore gli originali restano intatti e il file provvisorio viene rimosso.

### C. Suggerimenti: `crates/unhoard-rules`

Le regole della sezione 9, come funzione pura: dato un albero e i fatti sul sistema, produce suggerimenti. Non elimina nulla.

- **Riceve:** `Tree`, data corrente, soglie, luoghi noti del sistema (cartelle temporanee, Download, cache, profili), app in esecuzione, elementi ignorati.
- **Restituisce:** per ogni suggerimento la regola, il livello (sicuro, da valutare, informazione), l'azione proposta, i nodi, lo spazio e i dati per scrivere motivo e conseguenze. I testi non stanno nel crate, perché vanno tradotti.
- Le regole stanno in una tabella separata dal motore.
- Lo stesso spazio non è mai contato due volte tra regole diverse.
- Le regole sui programmi installati e sulla compressione sul posto arrivano dopo: lascia il punto di aggancio, non i segnaposto.
- Una regola in dubbio non propone nulla. "Sicuro" solo quando tutte le condizioni sono verificate.
- Le unità cloud che si presentano come dischi, per esempio Google Drive, non ricevono suggerimenti.

## Confini

- Non modificare `crates/unhoard-core`, `crates/unhoard-win`, `crates/unhoard`, i workflow esistenti e il piano di scansione. Ci sta lavorando il primo agente.
- Se ti serve qualcosa nell'albero, apri una PR piccola e separata con titolo `Core: ...` e spiega perché. Non aggirare il limite copiando codice.
- `Cargo.toml` alla radice e `Cargo.lock`: aggiungi solo le tue dipendenze. In caso di conflitto unisci `initial-development` nel tuo ramo.
- Dipendenze: poche, mantenute, con licenza compatibile con `MIT OR Apache-2.0`. Per l'impronta serve un algoritmo a 256 bit.
- I crate devono compilare e superare i test sia su Windows sia su macOS.
- L'interfaccia di `Tree` crescerà: usa solo i metodi pubblici.

## Come lavorare

- Parti da `initial-development`. Un ramo per ogni passo, con nomi che iniziano per `dupes-`, `archive-` o `rules-`, e una PR verso `initial-development`. Mai lavorare su `main`, `master` o `develop`. Niente worktree e niente force push.
- Per ogni parte scrivi prima un piano in italiano, `docs/plans/<parte>-plan.md`, con passi `- [ ]` da spuntare appena verificati. Nell'ultima PR della parte spostalo in `docs/plans/archivio/`: in `docs/plans/` di `initial-development` resta attivo solo quello di scansione.
- Codice, commenti e commit in inglese. Prima il test, poi il codice. I test scrivono solo in cartelle temporanee create da loro.
- Nessun `panic` su dati letti dal disco, nessuna ricorsione sulla profondità delle cartelle, nessun errore o file perso in silenzio, nessuna rete.
- Il codice lo scrive Claude. Codex e Gemini, se disponibili, si usano solo per le revisioni in sola lettura; altrimenti revisiona un subagente Claude diverso da chi ha scritto.
- Prima di ogni commit: `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`.
- La CI parte da sola quando cambia il codice. Non aspettarla a ogni passo, ma deve essere verde prima del merge. I test dei tuoi crate su macOS vanno in un workflow a parte, avviato a mano una volta alla fine di ogni parte.
- Il repository è pubblico: niente dati personali, percorsi dell'utente, nomi di file reali o segreti in codice, documenti, commit e PR.

## Consegna di ogni parte

La descrizione dell'ultima PR riporta:
- le funzioni pubbliche da usare, con un esempio breve;
- cosa è stato provato e su quali sistemi;
- decisioni prese dove il progetto lasciava libertà;
- cosa resta aperto e cosa serve dal primo agente.

Se una scelta cambia ciò che l'utente vedrà o può causare perdita di dati, e il progetto non la risolve, chiedi all'utente.
