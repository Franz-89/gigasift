# Compressione sul posto — piano di implementazione

- **Obiettivo** — Ridurre lo spazio occupato da programmi, giochi e cartelle scelte dall'utente senza toglierli: i file restano dove sono, si aprono come prima e si può tornare indietro con `Decomprimi`. Dalla finestra e dalla riga di comando.
- **Architettura** — Scelta dei file, protezioni, avanzamento, esito e registro stanno in `unhoard-actions` e `unhoard-app`, senza concetti di Windows. `unhoard-win` comprime e decomprime un file già aperto. CLI e finestra usano le stesse funzioni.
- **Spec** — [Documento di progetto](../superpowers/specs/2026-12-27-unhoard-design.md), sezioni 8, 9 e 11. Le differenze sono nella sezione "Che cosa cambia rispetto al progetto".
- **Per chi esegue** — Un task alla volta, un commit o più per task, una PR per fase verso `initial-development`. Le caselle si spuntano solo a passo verificato.

## Che cosa si è misurato

Il 2027-01-01, su Windows 10 con NTFS. Compressione provata su copie in una cartella temporanea; i programmi installati sono stati solo letti, a campione. Solo conteggi.

- Su 12 cartelle di programmi da almeno 1 GiB, 72,6 GiB in tutto, 11 risparmierebbero almeno il 15%: circa 25 GiB. L'unico gioco sopra 1 GiB risparmierebbe il 12%, quindi non verrebbe proposto.
- Una copia da 808 MB e 6.174 file scende a 457 MB con XPRESS8K, 441 con XPRESS16K, 487 con XPRESS4K e 355 con LZX.
- La chiamata diretta a Windows comprime quella copia in circa 5 secondi, `compact.exe` in 53. Con 4 o 8 file alla volta si guadagna poco: 3,8 e 4,3 secondi.
- La stima su campioni di 8 KiB prevede 417 MB contro 457 reali: è ottimista di circa il 9%.
- Data di modifica, contenuto, identificativo, attributi e flussi aggiuntivi restano uguali. Due nomi dello stesso file restano lo stesso file.
- Basta che un programma **apra** un file in scrittura, anche senza scriverci, perché Windows lo riporti a dimensione piena.
- Windows comprime anche un file su cui l'utente non ha il diritto di scrivere: il controllo tocca a Unhoard.
- Un file che non si riduce viene lasciato com'è da Windows, con un errore riconoscibile. Chi ha un file aperto in lettura non impedisce né la compressione né il ritorno.
- Una copia di un file compresso è normale. Un file con la vecchia compressione NTFS passa alla nuova e, tornando indietro, perde la prima.
- **Non si sa** se i programmi si aprano più lentamente: i tempi di lettura variavano troppo da una prova all'altra. Va misurato nella fase 1.
- La scansione di oggi mostra già lo spazio giusto dei file compressi, leggendo per cartelle.

## Che cosa cambia rispetto al progetto

- **Un'operazione a sé, fuori da `Rivedi e libera`.** Il progetto la metteva tra le azioni della revisione. Quella però toglie elementi e parla di Cestino; qui non si toglie nulla e si torna indietro. Mescolarle renderebbe la conferma meno chiara. Si apre da Programmi, da Suggerimenti e dal menu di una cartella, con una conferma propria.
- **La riga nei Suggerimenti non ha casella** e il suo spazio non entra nel totale selezionato, come per i programmi poco usati.

## Decisioni

- **Metodo: XPRESS8K.** LZX libererebbe circa un quinto in più, ma è più pesante da leggere ogni volta. Nessuna scelta nelle impostazioni.
- **Si salta, e si dice quanti:** file fino a 4 KiB, già compressi in qualunque modo, cifrati, sparsi, nel cloud, collegamenti, driver (`.sys`), file aperti in scrittura da altri, file su cui l'utente non ha il diritto di scrivere.
- **Mai:** Windows, radici di dischi, `Program Files`, `ProgramData`, `Users` e profili, `AppData` intera, profili di altri utenti, cartelle sincronizzate, dati di Unhoard. Una cartella dentro `Program Files` invece si può comprimere.
- **Solo NTFS su un disco locale.** Altrove il comando non c'è, e la CLI dice perché.
- **Annullare si può sempre**, tra un file e l'altro. Ciò che è già compresso resta valido e il risultato lo dice.
- **Prima di decomprimere** si controlla che ci sia spazio libero, con un margine. Si riportano indietro solo i file compressi con questo metodo, chiunque l'abbia fatto: Windows non dice chi è stato.
- **Lo spazio liberato è misurato** sui file dopo l'operazione, mai la stima. Se ci sono copie shadow lo spazio può tornare più tardi: il testo non promette l'effetto immediato sul disco.

## Vincoli globali

- Mai forzare un file in uso, mai cambiare permessi, attributi o date.
- Ogni file è ricontrollato appena aperto: stesso identificativo, dimensione e data visti nell'elenco, altrimenti si salta.
- `unhoard-app` e `unhoard-actions` compilano e passano i test su macOS. Testi in italiano e inglese nella finestra, in inglese nella CLI. I comandi esistenti conservano testi, JSON e codici di uscita.
- Nei test si comprimono solo cartelle create dal test. Nessun nome di programma dell'utente nel repository.
- Nessun processo esterno: niente `compact.exe`.

## Casi da non dimenticare

- File aperto in scrittura da un altro programma: saltato e contato — `a_file_open_for_writing_is_skipped`, task 1.2.
- Processo chiuso di colpo a metà: ogni file resta leggibile e identico — `killed_halfway_every_file_is_whole`, task 1.5.
- Disco quasi pieno mentre si decomprime — `undoing_stops_before_the_disk_is_full`, task 1.3.
- File con un secondo nome fuori dalla cartella: compresso una volta e contato una volta — `a_file_with_two_names_counts_once`, task 1.3.
- Aggiornamento dell'analisi subito dopo: dimensioni nuove senza una scansione completa — `a_refresh_sees_what_was_compressed`, task 1.5.

## Fase 1 — Motore e riga di comando

Alla fine `unhoard compress` e `unhoard decompress` funzionano su una cartella.

### Task 1.1: Che cosa si può comprimere

- **File** — Nuovo `crates/unhoard-actions/src/shrink.rs` con `shrink/tests.rs`; `guard.rs`.
- **Produce** — `Guard::judge_in_place(node) -> Result<(), Refusal>` e `Shrink { files, skipped }`, ricavati dall'albero, con i file contati una volta anche se hanno più nomi.

- [ ] **Passo 1:** Scrivere i test delle protezioni, luogo per luogo, e `a_folder_inside_programs_can_be_compressed`. Vederli fallire.
- [ ] **Passo 2:** Implementare giudizio ed elenco dei file. Test verdi anche su macOS.
- [ ] **Passo 3:** Commit `Choose what can be compressed in place`.

### Task 1.2: Un file su Windows

- **File** — Nuovo `crates/unhoard-win/src/act/shrink.rs`.
- **Produce** — `compress(file) -> Pressed { Done, NotWorth, Skipped(why) }` e `decompress(file)`, sul file tenuto aperto, senza condividere la scrittura.

- [ ] **Passo 1:** Scrivere i test su file temporanei: contenuto, data, identificativo, attributi e flussi invariati, `a_file_open_for_writing_is_skipped`, `a_file_that_does_not_shrink_stays_as_it_was`, `without_the_right_to_write_it_stays`, file di sola lettura, file già compresso da NTFS, percorso oltre 260 caratteri.
- [ ] **Passo 2:** Implementare con `FSCTL_SET_EXTERNAL_BACKING` e `FSCTL_DELETE_EXTERNAL_BACKING`. Verificare che il controllo dei diritti non apra il file in scrittura, perché lo decomprimerebbe.
- [ ] **Passo 3:** Commit `Compress one file where it is`.

### Task 1.3: Una cartella intera

- **File** — `crates/unhoard-actions/src/shrink.rs`, `plan.rs`, `journal.rs`; `crates/unhoard-win/src/act/operate.rs`.
- **Produce** — Esecuzione con avanzamento in byte, annullamento ed esito `Shrunk { before, after, compressed, skipped, stopped }`. Due nuove voci `Action::Compress` e `Action::Decompress` nel registro, una riga per cartella.

- [ ] **Passo 1:** Scrivere i test con il disco simulato: avanzamento, annullamento a metà, file cambiato, `a_file_with_two_names_counts_once`, `undoing_stops_before_the_disk_is_full`, registro scritto prima di iniziare.
- [ ] **Passo 2:** Implementare. Un registro di una versione precedente si legge ancora.
- [ ] **Passo 3:** Misurare con 1, 2 e 4 file alla volta su SSD e scegliere; su disco meccanico sempre uno.
- [ ] **Passo 4:** Commit `Compress and restore a folder`.

### Task 1.4: Stima

- **File** — `crates/unhoard-archive/src/estimate.rs` o modulo accanto; `crates/unhoard-win/src/act/shrink.rs`.
- **Produce** — `estimate_in_place(files, progress) -> u64`, a campioni, senza aprire file nel cloud.

- [ ] **Passo 1:** Scrivere i test: dati casuali senza risparmio, testo con risparmio, `the_estimate_is_not_above_the_truth_by_much` su una cartella compressa davvero.
- [ ] **Passo 2:** Implementare con blocchi di 8 KiB, arrotondamento allo spazio su disco e margine prudente. Obiettivo: errore entro 10 punti percentuali, mai oltre pochi secondi per cartella su SSD.
- [ ] **Passo 3:** Commit `Estimate what compressing in place saves`.

### Task 1.5: Comandi e prove su dischi veri

- **File** — Nuovo `crates/unhoard/src/cli/shrink.rs`; `args.rs`, `words.rs`, `log.rs`; `docs/json.md`, `README.md`; nuovo `docs/compression-decisions.md`; `virtual-disk.yml`.
- **Produce** — `unhoard compress <cartelle>` e `unhoard decompress <cartelle>` con `--dry-run`, `--yes` e `--json`, regole di conferma e codici di uscita di `zip`.

- [ ] **Passo 1:** Scrivere i test dei comandi, compresi senza terminale, annullamento con Ctrl+C e disco non NTFS.
- [ ] **Passo 2:** Implementare e aggiornare la documentazione.
- [ ] **Passo 3:** Aggiungere ai dischi virtuali di GitHub `killed_halfway_every_file_is_whole`, `a_refresh_sees_what_was_compressed`, l'accordo tra indice e cartelle su file compressi, e il rifiuto su exFAT e ReFS.
- [ ] **Passo 4:** Misurare la lettura a freddo, normale e compressa, alternando le prove finché i numeri sono stabili. Scriverla nei documenti e usarla per il testo di avviso sui giochi.
- [ ] **Passo 5:** PR, CI verde, unione. Dare all'utente i comandi per provare su una cartella scelta da lui.

## Fase 2 — Finestra

Alla fine si comprime e si torna indietro dalla finestra.

### Task 2.1: Stato comune

- **File** — Nuovo `crates/unhoard-app/src/shrink.rs`; `session.rs`, `worker.rs`, `text/`.
- **Produce** — `Command::Estimate`, `Command::Compress`, `Command::Decompress`, annullamento ed eventi. Una sola operazione che cambia il disco alla volta, comprese rimozioni e disinstallazioni. Alla fine l'analisi si aggiorna da sola.

- [ ] **Passo 1:** Scrivere i test di stato con un sistema finto: stima, avanzamento, annullamento, errore, operazione rifiutata mentre ne corre un'altra.
- [ ] **Passo 2:** Implementare. Testi italiani tradotti da Codex.
- [ ] **Passo 3:** Commit `Compress in place from the shared state`.

### Task 2.2: Menu, Programmi e conferma

- **File** — `crates/unhoard-ui/src/menus.rs`, `programs.rs`, `side.rs`, `model.rs`, `window.rs`; programmi finti della demo.
- **Produce** — `Comprimi…` e `Decomprimi…` nel menu di una cartella e nel dettaglio di un programma, mostrati solo dove si possono usare.

- [ ] **Passo 1:** Conferma con cartella, spazio attuale, risparmio stimato, file saltati e che cosa succede dopo un aggiornamento del programma. Pulsante sicuro predefinito. Per i giochi, l'avviso basato sulla misura del task 1.5.
- [ ] **Passo 2:** Avanzamento con `Annulla` mentre il resto della finestra si usa, poi spazio liberato davvero e file saltati, con il motivo.
- [ ] **Passo 3:** Tastiera, lettore di schermo, immagini nei tre temi a 96 e 144 DPI, prova della demo.
- [ ] **Passo 4:** PR, CI verde, unione.

## Fase 3 — Suggerimenti

Alla fine Unhoard dice da solo dove conviene.

### Task 3.1: Quali cartelle conviene comprimere

- **File** — Nuovo `crates/unhoard-app/src/shrink/advice.rs`; `settings.rs`; `crates/unhoard-ui/src/suggestions.rs`.
- **Produce** — Cartelle dei programmi elencati, sottocartelle di `Program Files` e dei negozi di giochi: almeno 1 GiB e almeno il 15% di risparmio stimato. Le due soglie sono nelle impostazioni.

- [ ] **Passo 1:** Scrivere i test: soglie, cartelle annidate contate una volta, cartella già compressa non riproposta, cartella ignorata, spazio fuori da ogni totale.
- [ ] **Passo 2:** Stimare in sottofondo dopo gli altri suggerimenti, con annullamento e risultati man mano. Un programma poco usato resta proposto prima per la disinstallazione, con una nota.
- [ ] **Passo 3:** Riga `Programmi da comprimere` che si apre sulle singole cartelle. `Comprimi…` vale per una o per tutte, una dopo l'altra, con una sola conferma che le elenca.
- [ ] **Passo 4:** `unhoard suggest` li mostra con il comando da usare. Il formato JSON aggiunge soltanto.
- [ ] **Passo 5:** Commit `Suggest what to compress in place`.

### Task 3.2: Verificare e provare con l'utente

- [ ] **Passo 1:** Controlli del workspace, macOS, `virtual-disk.yml` completo, `release-check.yml` e misure di fotogrammi e stima.
- [ ] **Passo 2:** Aggiornare README, documento di progetto e `docs/window-verification.md`. PR, CI verde, unione.
- [ ] **Passo 3:** Provare con l'utente la demo, poi un programma scelto da lui: comprimere, usarlo, decomprimere.

## Lasciati fuori

- Compressione automatica o ripetuta dopo gli aggiornamenti dei programmi.
- Compressione di Windows stesso (`CompactOS`), LZX e la vecchia compressione NTFS.
- Sul Mac il file system ha un meccanismo simile: se ne decide con la versione Mac.
