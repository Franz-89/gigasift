# Pubblicazione — piano di implementazione

- **Obiettivo** — Chiunque abbia Windows 10 o 11 può scaricare Gigasift, installarlo, trovarlo nel menu Start, usarlo anche da terminale e toglierlo senza residui.
- **Architettura** — GitHub compila, prova e prepara la versione scaricabile. Un programma di installazione Inno Setup e uno zip portatile contengono gli stessi due eseguibili: finestra e riga di comando. Il programma non va mai in rete.
- **Spec** — [Documento di progetto](../superpowers/specs/2026-12-27-unhoard-design.md), sezioni 3 e 13.
- **Per chi esegue** — Un task alla volta, una PR per fase verso `initial-development`. Le caselle si spuntano solo a passo verificato.

## Che cosa si è visto

- Il 2027-01-01 il nome "Unhoard" risulta già usato da altri due programmi per Windows dello stesso tipo, nati a fine ottobre 2026. Uno è su winget dal 2026-12-29 e occupa anche la parola breve `unhoard`. Un terzo, per iPhone, pulisce le foto.
- Nel repository il nome compare in 363 file. Cambiarlo prima della pubblicazione è un lavoro meccanico; dopo, costerebbe installazioni, collegamenti e dati già salvati.
- Oggi gli eseguibili non hanno icona né informazioni di versione, e il progetto non ha una versione scaricabile.
- Il programma si riavvia come amministratore. Se stesse in una cartella scrivibile dall'utente, un altro programma potrebbe sostituirlo e ottenere quei diritti.

## Decisioni

- **Nome:** Gigasift, scelto dall'utente il 2027-01-01. Non risulta su winget, su crates.io né tra i nomi dei repository GitHub; marchi e domini non sono stati controllati.
- **Installazione in `Program Files`**, con una conferma di Windows, per il motivo sopra. Lo zip portatile resta per chi non vuole installare.
- **Inno Setup e non un'installazione scritta da noi:** gli eseguibili sono due, e disinstallazione, chiusura della copia aperta e versioni precedenti sono già risolte. È accettato da winget.
- **Il comando da terminale** si aggiunge al `PATH` con una casella, accesa.
- **Nessuna firma** (scelta dell'utente). Windows può mostrare un avviso al primo avvio: il README lo dice, spiega come proseguire e dà le impronte dei file per controllarli.
- **Nessun aggiornamento automatico né controllo in rete** (scelta dell'utente). Per aggiornare si scarica la versione nuova e la si installa sopra la vecchia.
- **Nessuna pagina internet** (scelta dell'utente): la presentazione è il README, che deve essere fatto bene.
- **Le pubblicazioni partono da un'etichetta `vX.Y.Z`** su `initial-development`: non serve un ramo `main`.
- **Prima versione: 0.9.0.** Diventa 1.0.0 quando altri l'hanno usata senza problemi gravi.
- **Alla disinstallazione** scansioni salvate e impostazioni si tolgono solo se l'utente lo chiede. Il registro delle operazioni resta, perché dice che cosa è stato eliminato.

## Che cosa non c'è

- Microsoft Store, pubblicità, sito proprio, firma dei file.
- App per Mac.
- Aggiornamenti dal programma, canali di prova, statistiche d'uso.

## Vincoli globali

- Testi, JSON e codici di uscita dei comandi non cambiano, salvo il nome del programma.
- `unhoard-app` e `unhoard-actions` compilano e passano i test su macOS.
- Nessun dato personale, percorso o nome di programma dell'utente nel repository e nelle immagini: le schermate si fanno con la demo.
- Le prove di installazione si fanno su macchine GitHub, mai su questo PC; qui le fa l'utente.
- Nessuna pubblicazione o richiesta a winget senza un sì dell'utente per quella volta.

## Fase 1 — Identità

### Task 1.1: Nome nuovo

- **File:** tutti i crate, `README.md`, `docs/`, workflow, script.

- [x] **Passo 1:** Cambiare nome a crate, eseguibili, testi, cartella dei dati, finestra, blocchi tra processi e manifest. I piani archiviati restano come sono.
- [x] **Passo 2:** Verificare che nessun file salvato della versione vecchia venga letto, toccato o eliminato.
- [x] **Passo 3:** Tutte le prove, comprese quelle sui dischi virtuali e su macOS.
- [x] **Passo 4:** PR, CI verde, unione.
- [x] **Passo 5:** Rinominare il repository su GitHub, dopo il sì dell'utente, e cambiare `repository` in `Cargo.toml`.

### Task 1.2: Icona e informazioni di versione

- **File:** `assets/`, `build.rs` di finestra e riga di comando, `crates/gigasift-ui/src/window.rs`.

- [x] **Passo 1:** Preparare tre proposte di icona, viste a 16, 32, 48 e 256 pixel su sfondo chiaro e scuro, e farle scegliere all'utente. Scelta: la G come anello, con lo spicchio liberato.
- [x] **Passo 2:** Mettere icona, nome, versione e autore nei due eseguibili; icona nella finestra, nella barra delle applicazioni e nella richiesta di Windows.
- [x] **Passo 3:** Test che la versione negli eseguibili sia quella di `Cargo.toml`.
- [x] **Passo 4:** Sezione `Informazioni` nelle impostazioni: versione, licenza e indirizzo del progetto. L'indirizzo è solo testo: un browser aperto da qui avrebbe i diritti di amministratore. Le licenze delle librerie si aggiungono nel task 2.1, con il loro file.
- [x] **Passo 5:** Immagini nei tre temi, PR, CI verde, unione.

## Fase 2 — Installazione

### Task 2.1: Pacchetti

- **File:** `packaging/installer.iss`, `packaging/build.ps1`, `packaging/test-install.ps1`, `xtask/src/notices.rs`, `.github/workflows/package.yml`.

- [x] **Passo 1:** Raccogliere le licenze delle librerie in un file, che fallisce se resta vuoto.
- [x] **Passo 2:** Installazione in italiano e inglese, x64 e ARM64: menu Start, `PATH`, aggiornamento sopra una copia aperta, disinstallazione con la domanda sui dati.
- [x] **Passo 3:** Zip portatile con gli stessi file.
- [x] **Passo 4:** Prova su GitHub: installare, avviare il comando, aggiornare dalla versione precedente, disinstallare. Controllare che restino solo i dati dichiarati e che il `PATH` di prima sia intatto, anche se lungo.

### Task 2.2: Pubblicazione

- **File:** `.github/workflows/release.yml`, `docs/release.md`, `CHANGELOG.md`.

- [x] **Passo 1:** Da un'etichetta, GitHub esegue tutte le prove e prepara una bozza con pacchetti e impronte. Una versione diversa da `Cargo.toml` fallisce.
- [x] **Passo 2:** Prova completa fino alla bozza, senza pubblicare; poi la bozza di prova si elimina.
- [x] **Passo 3:** PR, CI verde, unione.

## Fase 3 — Prima versione pubblica

### Task 3.1: README e prove a mano

- **File:** `README.md`, `docs/images/`, `SECURITY.md`, `docs/window-verification.md`.

- [x] **Passo 1:** README per chi scarica: che cosa fa, schermate della demo, come si installa e che cosa fare con l'avviso di Windows, impronte, come si aggiorna, che cosa il programma non tocca, che non va in rete. Le istruzioni per compilare vanno in fondo.
- [ ] **Passo 2:** Prove dell'utente ancora aperte: programmi da disinstallare e compressione sul posto.
- [ ] **Passo 3:** Prove chieste dal progetto: un PC con Windows 11, un disco meccanico, un utente senza diritti di amministratore. Quelle che non si possono fare si dichiarano nel README.
- [ ] **Passo 4:** L'utente installa, usa, aggiorna e disinstalla la versione di prova.

### Task 3.2: Uscita

- [ ] **Passo 1:** Dopo il sì dell'utente, etichetta e pubblicazione della 0.9.0.
- [ ] **Passo 2:** Scaricare il file pubblicato e controllare impronta e aggiornamento dalla versione di prova.
- [ ] **Passo 3:** Dopo un altro sì, richiesta a winget.
- [ ] **Passo 4:** Archiviare il piano.
