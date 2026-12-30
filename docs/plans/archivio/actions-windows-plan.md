# Azioni su Windows: piano di implementazione

> **Per chi esegue:** sotto-skill richiesta: superpowers:subagent-driven-development, un task alla volta. Ogni passo da fare è una casella.

- **Obiettivo:** ciò che l'utente ha scelto e confermato finisce nel Cestino di Windows, o viene eliminato per sempre solo dopo una seconda conferma, senza mai toccare altro.
- **Architettura:** `unhoard-actions` (agente su Mac) decide, controlla e annota. Qui si realizzano su Windows i suoi contratti: `Platform`, i luoghi protetti, e quelli di `unhoard-archive` e `unhoard-dupes`. Il codice sta in `crates/unhoard-win/src/act/`, separato dalla scansione, che resta in sola lettura.
- **Stack:** Rust 2024, `windows-sys` 0.101; `windows` solo nelle prove sul Cestino.
- **Spec:** [documento di progetto](../../superpowers/specs/2026-12-27-unhoard-design.md), sezioni 4, 6, 8, 9 (duplicati) e 13. Contratti: documentazione di `crates/unhoard-actions/src/platform.rs`, `unhoard_archive::Platform`, `unhoard_dupes::Source`.

## Vincoli globali

- Valgono i vincoli del [piano di scansione](scan-engine-plan.md) su versioni, lingua, dati non fidati, rami e controlli prima del commit. Le decisioni R24 e R62 in [scan-engine-decisions.md](../../scan-engine-decisions.md): una scansione salvata non prova nulla.
- **In dubbio si rifiuta.** Se Windows non permette di essere certi, la risposta è un errore o `NoBin::Unknown`, mai un tentativo.
- Nessuna eliminazione definitiva fuori da `Platform::delete`.
- Mai attivare i privilegi di backup e ripristino, cambiare permessi o proprietario, chiudere programmi, forzare file in uso.
- Nessuna rete, nessuna modifica alle impostazioni di Windows. Le prove che cambiano le impostazioni del Cestino girano solo sulle macchine di GitHub.
- **Prove sul PC di una persona:** `cargo test` usa solo cartelle temporanee create dal test e non usa mai il Cestino vero. Le prove con il Cestino sono `#[ignore]`, richiedono il disco virtuale di `virtual-disk.ps1` e rifiutano di partire altrove.
- Percorsi, nomi e identificativi del contratto si confrontano byte per byte con quelli della scansione.
- `unhoard-actions` è dell'altro agente finché il suo piano non è archiviato: le modifiche ai contratti passano da una PR piccola con titolo `Actions: ...`.

## Punti da sorvegliare

- Processo avviato come amministratore con un *altro* account: il Cestino sarebbe quello dell'altro utente e il proprietario non lo vedrebbe. `bin_accepts` risponde `NoBin::Unknown` (2.1).
- Cestino disattivato o ridotto tra il controllo e lo spostamento: nessuna eliminazione definitiva (2.1).
- Programma registrato con cartella `C:\` o `C:\Program Files`: non deve trasformare tutto in "programma" (1.3).
- Cartella Documenti o Desktop spostata dentro OneDrive o su un altro disco: la protezione segue la posizione vera (1.3).
- Nome che differisce solo per maiuscole, punto finale o nome breve `NOME~1`: rifiutato, mai interpretato (1.2).

## Struttura dei file

| File | Responsabilità |
|---|---|
| `crates/unhoard-win/src/act/mod.rs` | `WinPlatform` e realizzazione di `unhoard_actions::Platform` |
| `crates/unhoard-win/src/act/item.rs` | Apertura componente per componente, stato, contenuto |
| `crates/unhoard-win/src/act/bin.rs` | Impostazioni e capienza del Cestino, spostamento, ricevuta |
| `crates/unhoard-win/src/act/delete.rs` | Eliminazione definitiva per handle |
| `crates/unhoard-win/src/act/places.rs` | Luoghi protetti di questo PC |
| `crates/unhoard-win/src/act/archive.rs`, `dupes.rs` | Contratti di zip e duplicati |
| `crates/unhoard-win/src/act/operate.rs` | Operazione completa: controlli, zip, registro, aggiornamento dell'albero |
| `crates/unhoard-win/tests/bin.rs` | Prove con il Cestino vero, solo su dischi virtuali |

## Fase 0: fatti prima del codice

### Task 0.1: come si comporta il Cestino

**File:** crea `crates/unhoard-win/tests/bin.rs`, `docs/recycle-bin.md`; modifica `.github/scripts/virtual-disk.ps1`, `.github/workflows/virtual-disk.yml`, `crates/unhoard-win/Cargo.toml`.

Prove su dischi virtuali NTFS, ReFS ed exFAT. Ogni risposta riporta la prova che la dimostra; ciò che non si può provare è scritto come tale.

1. `IFileOperation` con `FOFX_RECYCLEONDELETE` e senza finestre funziona in un processo elevato e senza ciclo di messaggi?
2. In `IFileOperationProgressSink::PreDeleteItem`, `TSF_DELETE_RECYCLE_IF_POSSIBLE` manca *prima* che un elemento venga eliminato per sempre? Casi: Cestino disattivato, elemento oltre la capienza, percorso troppo lungo dentro la cartella, volume senza Cestino. Un errore restituito da lì impedisce l'eliminazione?
3. `PostDeleteItem` indica l'elemento arrivato nel Cestino? L'identificativo del file resta uguale?
4. Quando il Cestino è pieno, le voci vecchie spariscono? In che momento e con quale ordine?
5. Dove si leggono capienza e disattivazione (`BitBucket\Volume\{guid}`, criteri `NoRecycleFiles` e `RecycleBinSize`)? Che cosa vale se la chiave manca?
6. Con le cartelle intorno tenute aperte senza `FILE_SHARE_DELETE`, lo spostamento riesce? E con l'elemento stesso aperto?
7. Quali file scrive Windows (`$R`, `$I`) e con quale formato? Uno spostamento per handle (`FileRenameInfoEx`) con una scheda `$I` scritta da noi è riconosciuto e ripristinabile da Windows?

- [x] **Passo 1:** test esplorativi per le sette domande e un lavoro `bin` nel workflow dei dischi virtuali, che rifiuta di partire fuori da GitHub.
- [x] **Passo 2:** `docs/recycle-bin.md` in inglese: domanda, risposta, prova, versione di Windows.
- [x] **Passo 3:** decisione del coordinatore, annotata nel documento: `IFileOperation` se 2, 3 e 6 danno garanzie; altrimenti lo spostamento per handle; se nessuno dei due basta, si torna dall'utente.
- [x] **Passo 4:** revisione, CI verde, merge.

## Fase 1: guardare senza toccare

I tre task sono indipendenti e procedono in parallelo.

### Task 1.1: disco scollegato prima della scansione per cartelle

**File:** `crates/unhoard-win/src/scanner.rs`, `walk.rs`, `tests/virtual_disk.rs`.

- [x] **Passo 1:** test: un volume montato in una cartella e smontato dopo l'elenco dei volumi dà `ScanError::NotFound`, non un albero vuoto, anche con `WalkScanner`. Una cartella scelta dall'utente, una cartella vuota vera e una condivisione di rete continuano a funzionare.
- [x] **Passo 2:** correzione con `check_mounted`, solo per `Target::Volume`.
- [x] **Passo 3:** revisione, CI e dischi virtuali verdi, merge.

### Task 1.2: apertura, stato e contenuto

**File:** crea `act/mod.rs`, `act/item.rs`; modifica `lib.rs`, `walk.rs` (condivide lettura delle cartelle e identificativi).

```rust
pub struct WinPlatform { .. }
impl WinPlatform {
    /// `root` is what was scanned. Fails if it is no longer the volume or folder of the scan.
    pub fn new(root: &Path, tree: &Tree, volume_id: u64, method: Method) -> io::Result<Self>;
}
pub struct Held { .. }   // the item and every folder around it, opened relative to each other
```

- `open` va da una cartella alla successiva con `NtCreateFile` relativo (come `store/private.rs`), senza seguire collegamenti e senza scaricare file cloud. Le cartelle intorno restano aperte senza `FILE_SHARE_DELETE`, quindi non si possono rinominare o scambiare.
- Il nome di ogni componente si confronta con quello che il disco dà per l'handle aperto.
- `state` e `contents` danno gli stessi valori della scansione che ha prodotto l'albero: identificativo, tipo, dimensione, secondi. `State::cloud` viene dagli attributi `RECALL`.
- `lasting_id` è falso per gli identificativi inventati dalla scansione per cartelle.

- [x] **Passo 1:** test su cartelle temporanee: nomi con maiuscole diverse, `..`, `\`, nome breve, punto o spazio finale, flusso; collegamento a metà percorso e come ultimo componente; file al posto di una cartella; radice sostituita; percorso oltre 260 caratteri; nome non valido in Unicode; cartella intorno non rinominabile finché `Held` esiste.
- [x] **Passo 2:** test: `state` e `contents` uguali all'albero di `WalkScanner`; su disco virtuale, uguali anche a quello di `NtfsScanner`. Contenuto non elencabile: errore, mai un elenco parziale. Profondità di 1.000 cartelle senza ricorsione.
- [x] **Passo 3:** implementazione.
- [x] **Passo 4:** revisione, CI e dischi virtuali verdi, merge.

### Task 1.3: luoghi protetti

**File:** crea `act/places.rs`.

```rust
pub struct Protected { pub places: Vec<Place>, pub missing: Vec<PathBuf> }
/// The places of this PC that lie in the scanned tree. An error if one that exists cannot be found in it.
pub fn protected_places(tree: &Tree, root: &Path) -> Result<Protected, PlacesError>;
```

| Luogo | Tipo |
|---|---|
| Cartella di Windows, file e cartelle di sistema nella radice, `$Recycle.Bin`, `System Volume Information`, `Recovery`, `Boot`, `EFI`, `WindowsApps` | `Locked` |
| `Windows\Temp` e le altre cartelle di Windows che una regola di `unhoard-rules` può proporre | `FreeInside` |
| Radici di `Program Files`, `Program Files (x86)`, `ProgramData`, `Users`, profilo dell'utente, `AppData` e sue tre cartelle, Desktop, Documenti, Download, Immagini, Musica, Video | `RootOnly` |
| Cartella di un programma registrato, solo dentro `Program Files` e mai la radice stessa o una cartella che contiene un altro luogo | `Program` |
| Profili degli altri utenti, dall'elenco dei profili di Windows | `OtherProfile` |
| Cartelle di sincronizzazione registrate in Windows e di OneDrive; tutto il volume se è un servizio cloud mostrato come disco | `Synced` |
| Dati di Unhoard e file del suo eseguibile, non la cartella | `OwnData` |

- I percorsi vengono dalle API di Windows (cartelle note, registro), mai da testo fisso come `C:\Windows`, e si cercano nell'albero con il nome vero sul disco.
- Un luogo che non esiste su questo PC è normale. Uno che esiste dentro la radice scansionata ma non nell'albero è un errore: non si agisce su quella scansione finché non è aggiornata.

- [x] **Passo 1:** test con una sorgente di percorsi simulata: ogni riga della tabella, cartelle note spostate, percorsi con maiuscole diverse e nomi brevi, `InstallLocation` vuota, tra virgolette, uguale a `C:\` o a `Program Files`, luogo fuori dalla radice, luogo mancante.
- [x] **Passo 2:** test su questo Windows in sola lettura: i luoghi veri si trovano e nessuno viene stampato.
- [x] **Passo 3:** implementazione.
- [x] **Passo 4:** revisione, CI verde, merge.

## Fase 2: agire

2.1 e 2.2 partono quando 0.1 e 1.2 sono uniti, 2.3 quando lo sono 1.2 e 1.3; poi procedono in parallelo.

### Task 2.1: Cestino

**File:** crea `act/bin.rs`; modifica `act/mod.rs`, `tests/bin.rs`.

- `bin_accepts` rifiuta quando Windows eliminerebbe per sempre o farebbe posto togliendo voci vecchie, con un margine del 5% della capienza e almeno 64 MiB. Impostazione non leggibile: `Unknown`. File solo nel cloud: `CloudOnly`.
- `recycle` sposta l'elemento per handle nella cartella del Cestino dell'utente, con una scheda `$I` scritta da noi, e rispetta tutte le condizioni di [recycle-bin.md](../../recycle-bin.md). `IFileOperation` non si usa: elimina per sempre un file oltre la capienza e risponde che è andato tutto bene.
- Ciò che non corrisponde a quel documento (versione della scheda, accessi della cartella, tipo di volume, utente diverso da quello della sessione) è `NoBin::Unknown`.
- `Receipt` contiene volume, identificativo e nome nel Cestino. `open_recycled` accetta solo la voce della ricevuta e consegna a `delete` anche la scheda `$I`. Qui si aggiunge `impl Platform`.

- [x] **Passo 1:** test su disco virtuale, ciascuno verificando che nessun file sia sparito: file, cartella, collegamento e giunzione (la destinazione resta); Cestino disattivato, anche dopo `bin_accepts`; elemento oltre la capienza; Cestino quasi pieno con voci vecchie ancora presenti dopo; percorso troppo lungo; elemento scambiato subito prima dello spostamento; file in uso; ripristino da Windows riuscito.
- [x] **Passo 2:** test su disco virtuale dell'eliminazione dal Cestino: `free_now` toglie solo ciò che ha spostato, non le voci precedenti né un elemento ripristinato; voci `$R` e `$I` sparite insieme.
- [x] **Passo 3:** test in memoria di capienza, margine, criteri e account diverso.
- [x] **Passo 4:** implementazione.
- [x] **Passo 5:** due revisioni (Codex e Gemini), dischi virtuali verdi, merge.

### Task 2.2: eliminazione definitiva

**File:** crea `act/delete.rs`; modifica `act/mod.rs`, `tests/bin.rs`.

- Eliminazione per handle con `FileDispositionInfoEx`, che ignora la sola lettura senza cambiarla; dove il file system non la conosce, si toglie l'attributo sull'elemento aperto e si rimette se l'eliminazione fallisce.
- Stato letto dall'elemento aperto senza condividere la scrittura, poi `approve`, poi eliminazione sullo stesso handle. Nessuna ricorsione. Una cartella si toglie solo se è vuota.
- La scheda `$I`, se l'elemento aperto ne porta una, si toglie per ultima. `open_recycled` e le prove con il Cestino vero sono nel task 2.1.

- [x] **Passo 1:** test su cartelle temporanee: file comparso, cambiato o rifiutato da `approve` che resta con le sue cartelle; file in uso; sola lettura, anche con un altro nome altrove; giunzione e collegamento, la destinazione resta; errore a metà e conteggio `left`; numerazione delle chiamate; 100.000 file e 1.000 livelli.
- [x] **Passo 2:** test su tutti i dischi virtuali: NTFS, ReFS, FAT32, exFAT e condivisione.
- [x] **Passo 3:** implementazione.
- [x] **Passo 4:** due revisioni (Codex e Gemini), CI e dischi virtuali verdi, merge.

### Task 2.3: contratti di zip e duplicati

**File:** crea `act/archive.rs`, `act/dupes.rs`.

```rust
impl unhoard_archive::Platform for ArchivePlatform { .. }
pub struct DupeSource<'t> { .. }   // implements unhoard_dupes::Source over WinPlatform
/// Folders the duplicate search leaves out: Windows, programs, app data, other profiles.
pub fn excluded_from_duplicates(tree: &Tree, protected: &Protected) -> Vec<NodeId>;
```

- `rename_new` è `MoveFileExW` senza sostituzione. `facts` guarda prima l'elenco della cartella e non apre mai un segnaposto cloud. Flussi: tutti tranne `Zone.Identifier`. `changed` è `ChangeTime`.
- `DupeSource::open` controlla l'identificativo del file e rifiuta i segnaposto cloud.

- [x] **Passo 1:** test: più nomi, flussi con e senza `Zone.Identifier`, file cifrato se il sistema lo permette, nome finale già esistente, spazio libero, ora legale, file sostituito, segnaposto simulato dagli attributi.
- [x] **Passo 2:** test completi con le due librerie: `survey` → `create` → `check_unchanged`, e `find` → `verify`, su cartelle temporanee.
- [x] **Passo 3:** implementazione.
- [x] **Passo 4:** revisione, CI verde, merge.

## Fase 3: tutto insieme

### Task 3.1: operazione completa

**File:** crea `act/operate.rs`; modifica `tests/bin.rs`. Richiede il registro di `unhoard-actions` (passo D dell'altro piano).

```rust
pub struct Operation<'a> { pub platform: &'a WinPlatform, pub journal: &'a Path, pub kept_copies: &'a [Group] }
/// Runs a reviewed plan: checks duplicates and makes archives right before each move.
pub fn operate(plan: &Plan<'_>, operation: &Operation<'_>, progress: &Progress) -> io::Result<Outcome<Receipt>>;
```

- Prima di ogni elemento: per un duplicato `verify`, per uno zip `create` e `check_unchanged`. Un controllo fallito lascia l'elemento dov'è. Se lo spostamento dell'originale non riesce, il nuovo archivio resta e il risultato lo dice.
- Il registro sta in `%LOCALAPPDATA%\Unhoard`, nella cartella protetta della scansione salvata, al massimo 8 MiB.
- Dopo l'operazione l'albero si aggiorna con le modifiche restituite e i percorsi da rileggere.

- [x] **Passo 1:** test su disco virtuale: selezione mista con file, cartella, zip, duplicato, luogo protetto ed elemento cambiato; albero aggiornato uguale a una scansione nuova; registro letto e completo; annullamento a metà; `free_now` dopo l'operazione.
- [x] **Passo 2:** implementazione.
- [x] **Passo 3:** revisione, tutti i controlli verdi, merge.

### Task 3.2: revisione finale e prova con l'utente

**File:** crea `xtask/src/try_actions.rs`; modifica `xtask/src/main.rs`.

- `cargo xtask try-actions <cartella nuova>` crea da sé la cartella e i file di prova, li mette nel Cestino vero e dice che cosa controllare. Rifiuta una cartella che esiste già e non accetta altri elementi.

- [x] **Passo 1:** revisione finale di tutta la parte con Codex e Gemini, un solo giro di correzioni, una nuova revisione.
- [x] **Passo 2:** comando di prova con test su cartelle temporanee e Cestino finto.
- [x] **Passo 3:** prova con l'utente fatta il 2026-12-30 dalla riga di comando (`unhoard delete`, `zip`, `duplicates --delete`, `delete --permanently`, `log`), su Windows 10 Pro 22H2, con file inventati su un disco NTFS locale: tutto a posto, un file ripristinato dal Cestino. La prova con `xtask try-actions` non è stata fatta: per spostare e liberare non serve più, perché `unhoard delete` e `zip` usano gli stessi `operate` e `free`. Restano non provati a mano: un'esecuzione che si sappia fatta da amministratore o da utente normale, e un disco di rete.
- [x] **Passo 4:** decisioni in `docs/windows-actions-decisions.md`, piano in `docs/plans/archivio/`.
