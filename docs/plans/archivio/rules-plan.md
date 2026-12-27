# Suggerimenti: piano di implementazione

- **Obiettivo:** dato un `Tree` e i fatti sul sistema, dire cosa conviene eliminare o comprimere, con quale sicurezza e quanto si recupera. Funzione pura: non legge il disco e non elimina nulla.
- **Autorità:** [documento di progetto](../../superpowers/specs/2026-12-27-unhoard-design.md), sezione 9; [incarico](../../handoff/second-agent.md), parte C.
- **Dipendenze:** solo `unhoard-core`.

## Regole comuni

- Solo metodi pubblici di `Tree`. Nessuna ricorsione, nessun panic, nessun testo per l'utente nel crate.
- Le regole sono dati in una tabella; il motore non conosce nessuna applicazione per nome.
- In dubbio non si propone nulla. "Sicuro" solo se ogni condizione è verificata.

## Contratto

```rust
pub fn suggest(tree: &Tree, facts: &Facts<'_>) -> Outcome
pub struct Outcome { pub suggestions: Vec<Suggestion>, pub questions: Vec<Question> }

pub struct Facts<'a> {
    pub now: i64,                          // Unix seconds
    pub thresholds: Thresholds,            // Default = values of the design document
    pub cloud_drive: bool,                 // a cloud service shown as a disk: no suggestions at all
    pub places: &'a [Place],               // { node, kind }
    pub running: Option<&'a [&'a str]>,    // executable names; None = unknown
    pub ignored: &'a [NodeId],
    pub unreadable: &'a [NodeId],          // folders the scan could not read completely
    pub whole_volume: bool,                // false: a `.git` above the scanned folder cannot be ruled out
    pub answers: &'a [Answer],
}
pub enum PlaceKind { Temp, Downloads, Desktop, Personal, Profile, LocalData, RoamingData, SharedData, Windows, Programs, OtherProfile, Synced, RecycleBin }

/// What only the disk can tell. The caller answers and calls `suggest` again; without an answer the rule stays silent.
pub enum Question { InUse(NodeId), Versioned(NodeId), ZipSaving { folder: NodeId, without: Vec<NodeId> } }
pub enum Answer { InUse(NodeId, bool), Versioned(NodeId, bool), ZipSaving { folder: NodeId, archive_bytes: u64 }, ZipRefused(NodeId) }

pub struct Suggestion {
    pub rule: RuleId, pub level: Level /* Safe | Review | Info */, pub action: Action /* Delete | Zip | EmptyRecycleBin | Choose | Explain */,
    pub nodes: Vec<NodeId>, pub bytes: u64, pub evidence: Evidence, pub synced: bool,
    pub after: Vec<NodeId>,                // folders to delete before zipping
}
pub fn project_internals(tree: &Tree) -> Vec<NodeId>   // regenerable folders and `.git`, to exclude them from the duplicate search
```

## Decisioni

- **Domande:** uso di un file, versionamento in Git e risparmio dello zip richiedono letture. Il crate dice cosa gli serve, chi chiama risponde. Così resta una funzione pura e si legge solo ciò che serve.
- **Spazio contato una volta:** le regole si valutano in ordine di tabella e ogni nodo proposto è "preso" con tutto ciò che contiene. Lo spazio di un suggerimento esclude ciò che è già preso.
- **Zip dopo i rigenerabili:** la domanda sul risparmio elenca le cartelle rigenerabili da togliere prima. Una cartella che contiene elementi presi da altre regole non riceve lo zip, e neppure un progetto la cui cartella rigenerabile può contenere dati dell'utente (`bin` di .NET, `target` di Maven).
- **Zone protette:** profili di altri utenti, `Windows`, programmi e dati delle app ricevono solo le regole che le nominano.
- **Condizioni sul contenuto:** una cartella che contiene parti non lette dalla scansione non riceve le regole che dipendono dall'età.
- **Età di una cartella:** conta anche la data della cartella stessa. I file appena estratti da un archivio conservano date vecchie: la data della cartella li protegge.
- **Sistema prima di tutto:** file di sistema e dischi virtuali si prendono prima di ogni regola che elimina, così nessuna può proporli.
- **Programmi fuori da `Program Files`:** una cartella con `.exe` o `.dll`, anche nelle sue sottocartelle tipiche (`bin`, `Win64`…), è un programma: i suoi file grandi non vengono proposti.
- **Contrassegni:** collegamenti, segnaposto cloud, elementi senza posto e nomi aggiuntivi non sono mai proposti; un file con più nomi non libera spazio e non viene proposto.
- **Cartelle sincronizzate:** il suggerimento porta `synced`, perché eliminare vale anche nel cloud.
- **Aggancio per le regole future:** programmi installati e compressione sul posto aggiungeranno righe alla tabella e varianti di `Question` e `Action`.

## Fase 1: motore e regole comuni

### Task 1.1: motore e cache

- [x] Luoghi, zone protette, elementi ignorati, spazio contato una volta
- [x] Temporanei: oltre 7 giorni sicuri, da 1 a 7 da valutare, meno di 1 giorno nulla; in uso o senza risposta, nulla
- [x] Cache dei browser solo a browser chiuso, mai cookie, password o cronologia; processi sconosciuti, nulla
- [x] Miniature, cache grafiche, segnalazioni di errore oltre 30 giorni
- [x] Cache di altre app chiuse, da valutare
- [x] Unità cloud: nessun suggerimento

### Task 1.2: file dell'utente e file di sistema

- [x] Programmi di installazione e download vecchi, senza sovrapposizioni
- [x] File grandi e fermi fuori dai programmi
- [x] Backup di telefoni, Cestino
- [x] File di sistema grandi e dischi virtuali: solo informazione

## Fase 2: sviluppo, zip e consegna

### Task 2.1: file rigenerabili

- [x] Riconosciuti dal file di progetto accanto: Rust, Node, .NET, Java, Python
- [x] Sicuri solo con progetto fermo da 30 giorni, file di lock accanto e non versionati; `bin` di .NET, Maven e `.tox` sempre da valutare
- [x] Versionamento: nessuna cartella `.git` sopra vale "no" solo se è stato scansionato l'intero volume; altrimenti si chiede. Un repository dentro la cartella la esclude sempre
- [x] Cache dei gestori di pacchetti, solo parti riscaricabili

### Task 2.2: cartelle ferme e consegna

- [x] Cartella più alta ferma da 12 mesi, esclusi i rigenerabili, almeno 100 MB, risparmio di almeno il 30%
- [x] Mai proposta se l'archivio la rifiuterebbe o se contiene programmi
- [x] Prova d'insieme: nessun nodo in due suggerimenti e somma non superiore al totale
- [x] Test verdi su Windows (CI) e macOS (workflow a mano)
- [x] Piano spostato in `docs/plans/archivio/`
