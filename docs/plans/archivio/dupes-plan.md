# Ricerca dei duplicati: piano di implementazione

- **Obiettivo:** dato un `Tree`, trovare file e cartelle con lo stesso contenuto, dire quanto si recupera e quale copia tenere. Il crate non elimina nulla.
- **Autorità:** [documento di progetto](../../superpowers/specs/2026-12-27-unhoard-design.md), sezione 9 "File duplicati"; [incarico](../../handoff/second-agent.md), parte A.
- **Dipendenze:** `unhoard-core`, `blake3` (solo Rust, senza compilatore C); `tempfile` nei test.

## Regole comuni

- Solo metodi pubblici di `Tree`. Nessuna ricorsione, nessun panic su dati del disco, nessun errore perso.
- Nessuna chiamata di sistema nel crate: i file si leggono tramite `Source`, fornito da chi chiama.
- Memoria proporzionale ai candidati, mai al contenuto: un buffer per lettore.

## Contratto

```rust
pub trait Source: Sync {
    type File: Read + Seek;
    /// Fails if the path no longer leads to the file with this node's file id.
    fn open(&self, node: NodeId) -> io::Result<Self::File>;
    fn stamp(&self, file: &Self::File) -> io::Result<Stamp>;
    /// Names in a directory as they are on the disk now. Used only before a deletion.
    fn list(&self, node: NodeId) -> io::Result<Vec<Vec<u8>>>;
    /// Data the comparison does not cover, such as alternate streams.
    fn has_extra_data(&self, node: NodeId) -> io::Result<bool>;
}
pub struct Stamp { pub size: u64, pub modified: i64, pub changed: i64 } // system units, compared only for equality
pub struct Options<'a> {
    pub within: Option<NodeId>,       // whole tree if None
    pub excluded: &'a [NodeId],       // with everything below
    pub unreadable: &'a [NodeId],     // folders the scan could not list completely
    pub transient: &'a [NodeId],      // Download, Desktop, temporary folders: worse place for the copy to keep
    pub min_size: u64,                // 1 MiB by default
    pub readers: NonZeroUsize,        // 1 on hard disks
}
pub struct Fingerprint { pub file_id: u64, pub stamp: Stamp, pub edges: [u8; 16], pub full: Option<[u8; 32]> }
pub fn find(tree, source, options, known: &[Fingerprint], progress) -> Result<Report, Cancelled>
pub struct Report { pub groups: Vec<Group>, pub recoverable: u64, pub unread: Vec<Unread>, pub fingerprints: Vec<Fingerprint> }
pub struct Cancelled { pub fingerprints: Vec<Fingerprint> }   // allows resuming
pub struct Group { pub kind: Kind /* Files | Folders */, pub members: Vec<NodeId>, pub keep: NodeId, pub reason: KeepReason, pub recoverable: u64, pub digest: [u8; 32] }
pub struct Unread { pub node: NodeId, pub cause: UnreadCause /* Changed | Io(io::Error) */ }
pub fn verify(tree, source, group, keep: NodeId, doomed: &[NodeId], progress) -> Result<Vec<Checked>, VerifyError>
```

## Decisioni

- **Radice:** in Windows la radice di un volume è nascosta e di sistema, quindi i suoi contrassegni non contano. Per ogni altra cartella, nascosta o di sistema vale per tutto ciò che contiene.
- **File con più nomi:** il primo nome partecipa, ma eliminarlo non libera spazio: è preferito come copia da tenere e non conta nel recuperabile.
- **Cartelle identiche:** stessi nomi relativi, stessa struttura e stesso contenuto. Il nome della cartella non conta. Per dichiararle identiche si leggono anche i file sotto la soglia, ma solo se struttura e dimensioni coincidono già. Una cartella con dentro qualcosa di escluso o non letto non è mai dichiarata identica; i suoi file restano confrontabili uno per uno.
- **Annidamento:** i gruppi si formano dalla cartella più alta. Tutto ciò che sta in una copia non tenuta è già contato e sparisce dai gruppi successivi; ciò che sta nella copia tenuta resta confrontabile con il resto.
- **Copia da tenere,** primo criterio che distingue: dentro una copia già tenuta, file con più nomi, fuori dai luoghi transitori, più vecchia, percorso più corto e poi primo in ordine. `KeepReason` riporta il criterio decisivo.
- **Verifica prima di eliminare:** rilegge per intero la copia da tenere e quelle da eliminare e confronta le impronte con quella del gruppo; per le cartelle ricontrolla anche l'elenco dei nomi. Rifiuta se la copia da tenere è tra quelle da eliminare. Le impronte note non si usano.

## Fase 1: ricerca

### Task 1.1: candidati

- [x] Esclusioni: zone, `CLOUD`, `LINK`, `SYSTEM`, `HIDDEN`, `EXTRA_NAME`, `SYNTHETIC`, nodi senza posto, fuori da `within`; radice nascosta ammessa
- [x] File almeno pari alla soglia, raggruppati per dimensione, solo gruppi di due o più
- [x] Un albero profondo 100.000 livelli non esaurisce lo stack

### Task 1.2: lettura e impronte

- [x] Inizio e fine, poi contenuto completo; file piccoli letti una sola volta
- [x] Differenza solo nel mezzo riconosciuta
- [x] Letture parallele con `readers`; con un lettore, un file alla volta in ordine di identificativo
- [x] File modificato durante la lettura o diverso dalla scansione: scartato e segnalato
- [x] Errore di lettura: segnalato, gli altri proseguono
- [x] Impronte note riutilizzate senza rileggere il contenuto; ignorate se il file è cambiato
- [x] Annullamento rapido, con le impronte già calcolate restituite

## Fase 2: gruppi

### Task 2.1: cartelle identiche e copia da tenere

- [x] Cartelle con stessa struttura e contenuto in un solo gruppo; una differenza in un file piccolo le separa
- [x] Solo il gruppo più esterno, contato una volta, anche con una terza copia della cartella interna altrove
- [x] Recuperabile sullo spazio allocato
- [x] Copia da tenere e motivo per ogni criterio

### Task 2.2: verifica prima di eliminare e consegna

- [x] Copia da tenere sparita, cambiata o inclusa tra quelle da eliminare: rifiuto
- [x] Copia da eliminare cambiata, o cartella con un file in più: quella copia è rifiutata, le altre no
- [x] Prova completa su file veri in una cartella temporanea
- [x] Test verdi su Windows (CI) e macOS (workflow a mano)
- [x] Piano spostato in `docs/plans/archivio/`
