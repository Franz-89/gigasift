# Pubblicazione — piano di implementazione

- **Obiettivo** — Chiunque abbia Windows 10 o 11 può scaricare il programma, installarlo senza avvisi spaventosi, trovarlo nel menu Start, usarlo anche da terminale, riceverne gli aggiornamenti e toglierlo senza residui.
- **Architettura** — GitHub compila e prova; il PC dell'utente firma e pubblica, come per Lanterna, perché il certificato chiede un codice dal telefono. Un programma di installazione Inno Setup e uno zip portatile contengono gli stessi due eseguibili: finestra e riga di comando. Il controllo degli aggiornamenti ha la logica in `unhoard-app` e rete, verifica e avvio in `unhoard-win`.
- **Spec** — [Documento di progetto](../superpowers/specs/2026-12-27-unhoard-design.md), sezioni 3 e 13.
- **Per chi esegue** — Un task alla volta, una PR per fase verso `initial-development`. Le caselle si spuntano solo a passo verificato.

## Che cosa si è visto

- Il 2027-01-01 il nome "Unhoard" risulta già usato da altri due programmi per Windows dello stesso tipo, nati a fine ottobre 2026. Uno è su winget dal 2026-12-29 e occupa anche la parola breve `unhoard`. Un terzo, per iPhone, pulisce le foto.
- Nel repository il nome compare in 363 file. Cambiarlo prima della pubblicazione è un lavoro meccanico; dopo, costerebbe installazioni, collegamenti e dati già salvati.
- Oggi gli eseguibili non hanno icona né informazioni di versione, e il progetto non ha una versione scaricabile.
- Il programma si riavvia come amministratore. Se stesse in una cartella scrivibile dall'utente, un altro programma potrebbe sostituirlo e ottenere quei diritti.

## Decisioni

- **Nome:** da scegliere con l'utente prima della fase 1. Se resta "Unhoard", il task 1.1 si salta e winget userà solo l'identificativo completo.
- **Installazione in `Program Files`**, con una conferma di Windows, per il motivo sopra. Lo zip portatile resta per chi non vuole installare.
- **Inno Setup e non un'installazione scritta da noi:** gli eseguibili sono due, e disinstallazione, chiusura della copia aperta e versioni precedenti sono già risolte. È accettato da winget.
- **Il comando da terminale** si aggiunge al `PATH` con una casella, accesa.
- **Firma:** eseguibili, installazione e disinstallazione, con il certificato già usato per Lanterna. La firma non garantisce che SmartScreen taccia dal primo giorno: il testo della pagina non lo promette.
- **Aggiornamenti:** controllo una volta al giorno, acceso e disattivabile; chiede a GitHub solo l'ultima versione e non invia nulla sul PC. Si scarica solo dopo un clic, e si avvia solo un file con impronta e firma giuste. Le copie portatili aprono la pagina.
- **Le pubblicazioni partono da un'etichetta `vX.Y.Z`** su `initial-development`: non serve un ramo `main`.
- **Prima versione: 0.9.0.** Diventa 1.0.0 quando altri l'hanno usata senza problemi gravi.
- **Alla disinstallazione** scansioni salvate e impostazioni si tolgono solo se l'utente lo chiede. Il registro delle operazioni resta, perché dice che cosa è stato eliminato.

## Che cosa non c'è

- Microsoft Store, pubblicità, sito proprio: la pagina è il README. Si valutano dopo le prime settimane.
- App per Mac.
- Aggiornamenti silenziosi, canali di prova, statistiche d'uso.

## Vincoli globali

- Testi, JSON e codici di uscita dei comandi non cambiano, salvo il nome del programma.
- `unhoard-app` e `unhoard-actions` compilano e passano i test su macOS.
- Nessun dato personale, percorso o nome di programma dell'utente nel repository e nelle immagini: le schermate si fanno con la demo.
- Le prove di installazione si fanno su macchine GitHub, mai su questo PC; qui le fa l'utente.
- Nessuna pubblicazione, firma o richiesta a winget senza un sì dell'utente per quella volta.

## Fase 1 — Identità

### Task 1.1: Nome nuovo

- **File:** tutti i crate, `README.md`, `docs/`, workflow, script.

- [ ] **Passo 1:** Cambiare nome a crate, eseguibili, testi, cartella dei dati, finestra, blocchi tra processi e manifest. I piani archiviati restano come sono.
- [ ] **Passo 2:** Verificare che nessun file salvato della versione vecchia venga letto, toccato o eliminato.
- [ ] **Passo 3:** Tutte le prove, comprese quelle sui dischi virtuali e su macOS.
- [ ] **Passo 4:** PR, CI verde, unione. Poi rinominare il repository su GitHub, dopo il sì dell'utente.

### Task 1.2: Icona e informazioni di versione

- **File:** `crates/unhoard-ui/assets/`, `build.rs` di finestra e riga di comando, `crates/unhoard-ui/src/window.rs`.

- [ ] **Passo 1:** Preparare tre proposte di icona, viste a 16, 32, 48 e 256 pixel su sfondo chiaro e scuro, e farle scegliere all'utente.
- [ ] **Passo 2:** Mettere icona, nome, versione e autore nei due eseguibili; icona nella finestra, nella barra delle applicazioni e nella richiesta di Windows.
- [ ] **Passo 3:** Test che la versione negli eseguibili sia quella di `Cargo.toml`.
- [ ] **Passo 4:** Sezione `Informazioni` nelle impostazioni: versione, licenza, pagina del progetto, licenze delle librerie.
- [ ] **Passo 5:** Immagini nei tre temi, PR, CI verde, unione.

## Fase 2 — Installazione

### Task 2.1: Pacchetti

- **File:** `packaging/installer.iss`, `packaging/build.ps1`, `xtask/`, `.github/workflows/release.yml`.

- [ ] **Passo 1:** Raccogliere le licenze delle librerie in un file, che fallisce se resta vuoto.
- [ ] **Passo 2:** Installazione in italiano e inglese, x64 e ARM64: menu Start, `PATH`, aggiornamento sopra una copia aperta, disinstallazione con la domanda sui dati.
- [ ] **Passo 3:** Zip portatile con gli stessi file.
- [ ] **Passo 4:** Prova su GitHub: installare, avviare il comando, aggiornare dalla versione precedente, disinstallare. Controllare che restino solo i dati dichiarati e che il `PATH` di prima sia intatto, anche se lungo.

### Task 2.2: Pubblicazione e firma

- **File:** `.github/workflows/release.yml`, `packaging/sign-release.ps1`, `docs/release.md`, `CHANGELOG.md`.

- [ ] **Passo 1:** Da un'etichetta, GitHub esegue tutte le prove e prepara una bozza con pacchetti e impronte. Una versione diversa da `Cargo.toml` fallisce.
- [ ] **Passo 2:** Lo script sul PC ricompila dall'etichetta, firma, verifica ogni firma, sostituisce i file della bozza e pubblica. Di base prova soltanto, senza cambiare nulla su GitHub.
- [ ] **Passo 3:** Prova completa senza pubblicare; per la firma l'utente collega SimplySign.
- [ ] **Passo 4:** PR, CI verde, unione.

## Fase 3 — Aggiornamenti

### Task 3.1: Controllo e installazione

- **File:** `crates/unhoard-app/src/update.rs`, `crates/unhoard-win/src/update.rs`, impostazioni e finestra.

- [ ] **Passo 1:** Scrivere i test: versione uguale, più vecchia e più nuova; risposta illeggibile; niente rete; impronta sbagliata; firma assente o di un altro; file di un altro indirizzo; controllo spento.
- [ ] **Passo 2:** Controllo al giorno, interruttore e `Controlla ora` nelle impostazioni.
- [ ] **Passo 3:** Avviso discreto nella finestra; con un clic scarica in una cartella protetta, verifica e avvia l'installazione. Mai durante un'eliminazione, una compressione o una disinstallazione.
- [ ] **Passo 4:** Traduzioni, immagini, PR, CI verde, unione.

## Fase 4 — Prima versione pubblica

### Task 4.1: Pagina e prove a mano

- **File:** `README.md`, `docs/images/`, `SECURITY.md`, `docs/window-verification.md`.

- [ ] **Passo 1:** README per chi scarica: che cosa fa, schermate della demo, come si installa, che cosa il programma non tocca, che cosa va in rete. Le istruzioni per compilare vanno in fondo.
- [ ] **Passo 2:** Prove dell'utente ancora aperte: programmi da disinstallare e compressione sul posto.
- [ ] **Passo 3:** Prove chieste dal progetto: un PC con Windows 11, un disco meccanico, un utente senza diritti di amministratore. Quelle che non si possono fare si dichiarano nella pagina.
- [ ] **Passo 4:** L'utente installa, usa, aggiorna e disinstalla la versione di prova firmata.

### Task 4.2: Uscita

- [ ] **Passo 1:** Dopo il sì dell'utente, etichetta, firma e pubblicazione della 0.9.0.
- [ ] **Passo 2:** Scaricare il file pubblicato e controllare impronta, firma e aggiornamento dalla versione di prova.
- [ ] **Passo 3:** Dopo un altro sì, richiesta a winget.
- [ ] **Passo 4:** Archiviare il piano.
