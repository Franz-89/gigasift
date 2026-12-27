# Motore di scansione: piano di implementazione

> **Per chi esegue:** sotto-skill richiesta: superpowers:subagent-driven-development oppure superpowers:executing-plans, un task alla volta. Ogni passo è una casella `- [ ]`.

- **Obiettivo:** `unhoard scan C:` misura un disco vicino al limite di velocità dell'hardware e, dalla seconda volta, aggiorna i dati in un secondo o meno.
- **Architettura:**
  - `unhoard-core` contiene l'albero dei file e la scansione salvata, senza dipendenze dal sistema operativo.
  - `unhoard-win` riempie l'albero in due modi: leggendo l'indice NTFS (MFT) dal volume, oppure attraversando le cartelle quando mancano i privilegi o il file system è diverso.
  - `unhoard` è l'eseguibile, per ora solo da riga di comando.
- **Stack:** Rust 2024, Win32 tramite `windows-sys`, `crc32fast`, `serde_json`, `cargo-nextest`.
- **Spec:** [2026-12-27-unhoard-design.md](../../superpowers/specs/2026-12-27-unhoard-design.md), sezioni 2, 4, 6, 7 e 13.

## Piani successivi

Un piano alla volta, scritto quando il precedente è concluso e archiviato in `docs/plans/archivio/`:

1. **Motore di scansione** (questo).
2. **Azioni:** protezioni, Cestino, registro delle operazioni. Regole dei suggerimenti e zip sono affidati al [secondo agente](../../handoff/second-agent.md).
3. **Duplicati:** ricerca affidata al [secondo agente](../../handoff/second-agent.md); qui restano le cartelle di Windows da escludere.
4. **Interfaccia Windows:** finestra, Cartelle, Mappa, Suggerimenti, Duplicati, revisione.
5. **Programmi e compressione sul posto:** elenco, ultimo uso, disinstallazione, residui.
6. **Pubblicazione:** installer, aggiornamenti, firma, pagina del progetto.
7. **Mac:** con un proprio documento di progetto.

## Vincoli globali

- Rust 1.100.1, edizione 2024, licenza `MIT OR Apache-2.0`. Destinazioni: `x86_64-pc-windows-msvc`, `aarch64-pc-windows-msvc`; `unhoard-core` anche `aarch64-apple-darwin`.
- Windows 10 versione 1809 o successiva e Windows 11.
- Crate esterni ammessi: `windows-sys` 0.101, `crc32fast`, `serde`, `serde_json`; `tempfile` solo nei test. `unhoard-core` usa solo `crc32fast`.
- `unhoard-core` non contiene `cfg(windows)`, chiamate di sistema o separatori di percorso fissi. I nomi sono byte: WTF-8 su Windows, UTF-8 su Mac.
- La scansione è in sola lettura: il volume si apre senza diritti di scrittura. L'unico file scritto è la scansione salvata, in `%LOCALAPPDATA%\Unhoard`.
- Nessuna rete. Nessuna modifica alle impostazioni di Windows.
- Memoria: 96 byte o meno per elemento, esclusi i byte del nome (120 con nomi di 24 byte in media). I nomi si conservano sempre per intero.
- Un file con più nomi conta una volta sola. Collegamenti e punti di giunzione non si seguono mai.
- Dati letti dal disco, scansione salvata compresa, sono non fidati: un valore errato produce un errore o un record saltato, mai un panic.
- Codice, commenti, messaggi e commit in inglese. Lavoro sul ramo `initial-development`, senza worktree.
- I test non toccano mai dischi reali in scrittura. I dischi virtuali si creano solo nella CI.
- Prima di ogni commit: `cargo fmt --all --check`, `cargo clippy --workspace --all-targets --quiet -- -D warnings`, `cargo nextest run --workspace`. Dopo ogni commit: push, senza attendere la CI.
- La CI parte solo quando serve: controlli Windows se cambiano codice o file di build; test di `unhoard-core` su macOS solo se cambiano quel crate o i file di build; build ARM64 e dischi virtuali solo a mano, una volta alla fine di ogni fase. Una fase si chiude solo con tutti i controlli verdi. Dove un passo dice "CI verde", vale questa regola.

## Punti da sorvegliare

Casi che la spec implica e che è facile dimenticare, ciascuno con il task che lo prova:

- Scansione salvata troncata o rovinata: si rifà la scansione completa, senza errori per l'utente (1.3, 4.2).
- Unità scollegata o errore di lettura a metà: errore chiaro, scansione salvata precedente intatta (3.3).
- Nomi non validi in Unicode e percorsi oltre 260 caratteri: contati e mostrati (2.2).
- MFT molto frammentata, descritta da più record: letta per intero (3.2).
- Cartella spostata dentro un'altra mentre la scansione è in corso: nessun ciclo, nessun doppio conteggio (1.1, 4.1).

## Struttura dei file

| File | Responsabilità |
|---|---|
| `crates/unhoard-core/src/record.rs` | Descrizione di un file, indipendente dal sistema |
| `crates/unhoard-core/src/tree.rs` | Albero compatto, totali, percorsi |
| `crates/unhoard-core/src/change.rs` | Applicazione delle modifiche all'albero |
| `crates/unhoard-core/src/snapshot.rs` | Salvataggio e lettura della scansione |
| `crates/unhoard-core/src/scan.rs` | Interfaccia che ogni sistema implementa |
| `crates/unhoard-win/src/volume.rs` | Elenco e proprietà dei volumi |
| `crates/unhoard-win/src/walk.rs` | Scansione per cartelle |
| `crates/unhoard-win/src/ntfs/record.rs` | Interpretazione di un record MFT |
| `crates/unhoard-win/src/ntfs/layout.rs` | Posizione dell'MFT e piano di lettura |
| `crates/unhoard-win/src/ntfs/reader.rs` | Lettura dal volume e scansione parallela |
| `crates/unhoard-win/src/ntfs/journal.rs` | Registro modifiche e aggiornamento |
| `crates/unhoard-win/src/scanner.rs` | Scelta del metodo, salvataggio, ripiego |
| `crates/unhoard/src/main.rs`, `cli.rs` | Riga di comando |
| `xtask/src/bench.rs` | Misure ripetibili |

## Fase 1: albero e scansione salvata

### Task 1.1: workspace e albero dei file

**File:** crea `Cargo.toml`, `rust-toolchain.toml`, `.gitignore`, `.cargo/config.toml`, `.config/nextest.toml`, `.githooks/pre-commit`, `LICENSE-MIT`, `LICENSE-APACHE`, `README.md`, `.github/workflows/ci.yml`, `crates/unhoard-core/{Cargo.toml,src/lib.rs,src/record.rs,src/tree.rs}`, `crates/unhoard-core/tests/tree.rs`.

**Produce:**

```rust
// record.rs
pub struct Link<'a> { pub parent_id: u64, pub name: &'a [u8] }
pub struct Record<'a> {
    pub file_id: u64,
    pub links: &'a [Link<'a>],
    pub logical: u64,
    pub allocated: u64,
    pub modified: i64, // Unix seconds
    pub flags: Flags,
}
// Flags(u16) constants: DIRECTORY, LINK, CLOUD, COMPRESSED, SYSTEM, HIDDEN, EXTRA_NAME, SYNTHETIC

// tree.rs
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct NodeId(pub u32);
pub struct Totals { pub logical: u64, pub allocated: u64, pub files: u64, pub dirs: u64, pub newest: i64 }
impl TreeBuilder {
    pub fn new(root_file_id: u64, root_name: &[u8]) -> Self;
    pub fn add(&mut self, record: &Record<'_>);
    pub fn finish(self) -> Tree;
}
impl Tree {
    pub fn root(&self) -> NodeId;
    pub fn len(&self) -> usize;
    pub fn name(&self, id: NodeId) -> &[u8];
    pub fn flags(&self, id: NodeId) -> Flags;
    pub fn file_id(&self, id: NodeId) -> u64;
    pub fn totals(&self, id: NodeId) -> Totals;       // includes the node itself
    pub fn parent(&self, id: NodeId) -> Option<NodeId>;
    pub fn children(&self, id: NodeId) -> impl Iterator<Item = NodeId> + '_;
    pub fn path(&self, id: NodeId) -> Vec<&[u8]>;     // components, root first
    pub fn nodes_of(&self, file_id: u64) -> Vec<NodeId>;
    pub fn orphans(&self) -> Option<NodeId>;          // synthetic node, child of root
    pub fn heap_bytes(&self) -> usize;
}
```

Regole: i record arrivano in qualsiasi ordine. Il primo nome di un file porta le dimensioni; gli altri hanno `EXTRA_NAME` e dimensione zero. Un record con cartella superiore mancante, o parte di un ciclo, finisce sotto il nodo `orphans`. Il conteggio `files` esclude cartelle e nomi aggiuntivi.

- [x] **Passo 1:** creare il workspace copiando le convenzioni di `RustTaskManager` (toolchain, CRT statico, hook di formattazione, profilo `ci` di nextest, profilo release). `README.md` in inglese: scopo, stato "in development", comandi di build e test.
- [x] **Passo 2:** scrivere i test in `tests/tree.rs`:

```rust
totals_are_summed_up_to_the_root_in_any_insertion_order // root/a/b.txt allocated 4096 + root/c.txt 8192, all 6 orders: root 12288, files 2, dirs 2
extra_names_count_once                 // one file, links in a/ and b/: root.files == 1, allocated once, nodes_of == 2
missing_parent_goes_to_orphans         // parent_id 999: orphans() is Some, its size is in root totals
parent_cycle_goes_to_orphans           // 10 -> 11 -> 10: finish() returns, both under orphans
non_unicode_names_survive              // name [0xED,0xA0,0x80] comes back unchanged
path_lists_components_from_root
memory_stays_within_budget             // 1_000_000 files, 24-byte names, 50 per directory: heap_bytes() / len() <= 120
```

- [x] **Passo 3:** eseguire `cargo nextest run -p unhoard-core`. Atteso: errore di compilazione, tipi mancanti.
- [x] **Passo 4:** implementare `record.rs` e `tree.rs`. Nodi in un solo vettore con indici a 32 bit (cartella superiore, primo figlio, successivo) e nomi in un unico blocco di byte; la ricerca per `file_id` usa un vettore ordinato, non una mappa.
- [x] **Passo 5:** rieseguire i test. Atteso: tutti superati.
- [x] **Passo 6:** creare la CI: su `windows-latest` formattazione, clippy, test e build release; build release incrociata ARM64; workflow separato `core-macos.yml` su `macos-latest` con `cargo nextest run -p unhoard-core`, solo se cambiano il crate o i file di build; build ARM64 in `release-check.yml`, avviata a mano. Modifiche ai soli `.md` non avviano nulla.
- [x] **Passo 7:** eseguire `cargo check -p unhoard-core --target aarch64-apple-darwin`. Atteso: nessun errore.
- [x] **Passo 8:** commit `Add workspace and compact file tree`, push, CI verde su tutti i job.

### Task 1.2: modifiche all'albero

**File:** crea `crates/unhoard-core/src/change.rs`, `crates/unhoard-core/tests/change.rs`; modifica `tree.rs`, `lib.rs`.

**Usa:** `Tree`, `Record`. **Produce:**

```rust
pub struct OwnedLink { pub parent_id: u64, pub name: Vec<u8> }
pub struct OwnedRecord { /* same fields as Record, with links: Vec<OwnedLink> */ }
pub enum Change { Set(OwnedRecord), Remove { file_id: u64 } }
impl Tree { pub fn apply(&mut self, changes: &[Change]); }
```

`Set` crea, aggiorna, rinomina o sposta: sostituisce tutti i nomi del file. L'ordine dentro `changes` non conta. Rimuovere una cartella i cui figli non sono nell'elenco li porta sotto `orphans`.

- [x] **Passo 1:** scrivere i test in `tests/change.rs`:

```rust
grow_shrink_and_remove_update_every_ancestor
move_directory_moves_its_totals
child_listed_before_its_new_parent_is_attached
adding_and_removing_an_extra_name_keeps_the_size_once
moving_a_directory_into_its_own_child_does_not_loop   // both under orphans
applying_changes_equals_building_from_scratch         // 200 seeded random sequences of 500 changes; compare sorted (path, totals)
```

- [x] **Passo 2:** eseguire `cargo nextest run -p unhoard-core`. Atteso: errore di compilazione su `Change`.
- [x] **Passo 3:** implementare `apply`. I nodi rimossi restano come posti riutilizzabili, così gli altri `NodeId` non cambiano.
- [x] **Passo 4:** rieseguire i test. Atteso: tutti superati.
- [x] **Passo 5:** commit `Apply incremental changes to the file tree`, push, CI verde.

### Task 1.3: scansione salvata

**File:** crea `crates/unhoard-core/src/snapshot.rs`, `crates/unhoard-core/src/scan.rs`, `crates/unhoard-core/tests/snapshot.rs`; modifica `lib.rs`.

**Produce:**

```rust
// snapshot.rs
pub struct SnapshotMeta { pub volume_id: u64, pub taken_at: i64, pub cursor: Vec<u8> } // cursor: opaque, platform-defined
pub enum SnapshotError { Io(std::io::Error), NotASnapshot, UnsupportedVersion(u32), Corrupt }
pub fn save(tree: &Tree, meta: &SnapshotMeta, out: &mut impl Write) -> std::io::Result<()>;
pub fn load(input: &mut impl Read) -> Result<(Tree, SnapshotMeta), SnapshotError>;

// scan.rs
pub enum Method { FileIndex, Walk }
pub struct ScanOutcome { pub tree: Tree, pub meta: SnapshotMeta, pub method: Method, pub unreadable: u64 }
pub enum FullScanReason { NoSnapshot, SnapshotUnusable, VolumeChanged, HistoryLost, TooManyChanges, Requested, NotSupported }
pub enum Refresh { Updated { changed: u64 }, FullScanNeeded(FullScanReason) }
pub enum ScanError { AccessDenied, NotFound, Cancelled, Io(std::io::Error), Unsupported(String) }
pub struct Progress { /* atomics: items, bytes_done, bytes_total, cancelled */ }
pub trait Scanner {
    fn scan(&self, progress: &Progress) -> Result<ScanOutcome, ScanError>;
    fn refresh(&self, tree: &mut Tree, meta: &mut SnapshotMeta, progress: &Progress) -> Result<Refresh, ScanError>;
}
```

Formato: firma `UNHD`, versione `1` a 32 bit little-endian, metadati, nodi, nomi, CRC32 finale. Alla lettura si controllano lunghezze, indici e assenza di cicli prima di costruire l'albero; la memoria non si riserva mai in base a una lunghezza non ancora verificata.

- [x] **Passo 1:** scrivere i test in `tests/snapshot.rs`:

```rust
round_trip_keeps_tree_and_meta             // including removed slots, extra names, orphans
truncated_at_every_length_is_an_error      // small tree, every prefix: Err, no panic
any_flipped_byte_is_an_error               // every byte of a small snapshot
valid_crc_with_out_of_range_index_is_corrupt
valid_crc_with_cycle_is_corrupt
newer_version_is_unsupported               // version 2 -> UnsupportedVersion(2)
```

- [x] **Passo 2:** eseguire i test. Atteso: errore di compilazione.
- [x] **Passo 3:** implementare `snapshot.rs` e `scan.rs`.
- [x] **Passo 4:** rieseguire i test. Atteso: tutti superati.
- [x] **Passo 5:** commit `Save and load scans`, push, CI verde.

## Fase 2: scansione per cartelle e riga di comando

### Task 2.1: volumi

**File:** crea `crates/unhoard-win/{Cargo.toml,src/lib.rs,src/volume.rs}`, `crates/unhoard/{Cargo.toml,build.rs,src/main.rs,src/cli.rs}`, `crates/unhoard/tests/cli.rs`.

**Produce:**

```rust
pub enum DriveKind { Fixed, Removable, Network, Other }
pub struct Volume {
    pub root: String, pub label: String, pub file_system: String, pub volume_id: u64,
    pub total: u64, pub free: u64, pub kind: DriveKind, pub rotational: Option<bool>,
}
pub fn list_volumes() -> Vec<Volume>;                       // skips drives with no media
pub fn volume_of(path: &Path) -> Result<Volume, ScanError>;
pub fn is_elevated() -> bool;
```

- [x] **Passo 1:** scrivere i test: `volume_of_temp_dir_matches_list_volumes`, `missing_drive_is_not_found`, e in `cli.rs` `volumes_json_lists_the_system_drive` (campi `root`, `file_system`, `total`, `free`, `kind`, `rotational`) e `unknown_command_exits_with_2`.
- [x] **Passo 2:** eseguire `cargo nextest run --workspace`. Atteso: errore di compilazione.
- [x] **Passo 3:** implementare `volume.rs` e il comando `unhoard volumes [--json]`. Manifesto dell'eseguibile: `asInvoker`, percorsi lunghi abilitati, UTF-8.
- [x] **Passo 4:** rieseguire i test. Atteso: tutti superati.
- [x] **Passo 5:** commit `List volumes from the command line`, push, CI verde.

### Task 2.2: scansione per cartelle

**File:** crea `crates/unhoard-win/src/walk.rs`, `crates/unhoard-win/tests/walk.rs`; modifica `cli.rs`, `tests/cli.rs`.

**Produce:** `pub struct WalkScanner { pub root: PathBuf, pub threads: usize }`, che implementa `Scanner`; `refresh` restituisce sempre `FullScanNeeded(NotSupported)`; `pub fn default_threads(volume: &Volume) -> usize`: 2 se il disco è meccanico o rimovibile, 4 se di rete, altrimenti il doppio dei core fino a 32.

Comando: `unhoard scan <unità o cartella> [--json] [--top N] [--full] [--no-save]`. Campi JSON: `method`, `full_scan_reason`, `scan_seconds`, `total_seconds`, `files`, `dirs`, `logical`, `allocated`, `volume_used`, `unattributed`, `unreadable`, `peak_memory`, `top` (percorso e spazio allocato). `volume_used` e `unattributed` sono `null` se si scansiona una cartella. Codici di uscita: 0 riuscito, 1 errore, 2 uso errato.

- [x] **Passo 1:** scrivere i test in `tests/walk.rs`, su cartelle temporanee:

```rust
sizes_match_the_files_created
hard_link_counts_once
junction_to_parent_is_not_followed      // junction loop: terminates, node has LINK
path_longer_than_260_is_counted         // 6 levels of 60 characters
unpaired_surrogate_name_is_counted
sparse_file_reports_allocated_below_logical
unreadable_directory_is_counted_not_fatal
cancel_stops_the_scan                   // Err(Cancelled)
```

  e in `cli.rs` `scan_folder_json_has_all_fields`, `scan_missing_folder_exits_with_1`.
- [x] **Passo 2:** eseguire i test. Atteso: errore di compilazione.
- [x] **Passo 3:** implementare con `GetFileInformationByHandleEx` e `FileIdExtdDirectoryInfo`, ripiegando su `FileFullDirectoryInfo` dove non è supportato (FAT32, alcune reti). Stesso identificativo già visto: nome aggiuntivo.
- [x] **Passo 4:** rieseguire i test. Atteso: tutti superati.
- [x] **Passo 5:** commit `Scan folders in parallel`, push, CI verde.

## Fase 3: scansione veloce NTFS

### Task 3.1: interpretazione di un record

**File:** crea `crates/unhoard-win/src/ntfs/{mod.rs,record.rs}`, `crates/unhoard-win/tests/ntfs_record.rs`, `crates/unhoard-win/tests/support/record_builder.rs`.

**Produce:**

```rust
pub struct Run { pub lcn: Option<u64>, pub clusters: u64 } // None: sparse
pub enum AttributeList { Resident(Vec<u64>), NonResident { runs: Vec<Run>, len: u64 } } // record references
pub struct ParsedRecord {
    pub file_id: u64,          // record number | sequence << 48
    pub base_id: Option<u64>,  // set on extension records
    pub links: Vec<OwnedLink>,
    pub logical: u64, pub allocated: u64, pub modified: Option<i64>,
    pub flags: Flags, pub attribute_list: Option<AttributeList>,
}
pub enum RecordError { BadSignature, BadFixup, BadAttribute }
pub fn parse_record(buf: &mut [u8], number: u64) -> Result<Option<ParsedRecord>, RecordError>; // None: not in use
pub fn decode_runs(bytes: &[u8]) -> Result<Vec<Run>, RecordError>;
```

Regole:
- Correzione di fine settore ogni 512 byte, qualunque sia la dimensione del record (1 o 4 KB).
- Nomi: si ignorano quelli solo DOS (spazio dei nomi 2).
- `logical`: dimensione del flusso `$DATA` senza nome.
- `allocated`: somma di tutti gli attributi non residenti con VCN iniziale 0; per quelli compressi o sparsi si usa la dimensione compressa. Così rientrano flussi alternativi, indici delle cartelle e file compressi da Windows.
- `LINK` solo per collegamenti simbolici e punti di giunzione; `CLOUD` per i segnaposto cloud; `COMPRESSED` per la compressione NTFS e per quella dei programmi.
- I record da 0 a 15, tranne la radice (5), hanno `SYSTEM`.

- [x] **Passo 1:** scrivere `record_builder.rs`, che compone record validi, e i test:

```rust
resident_file; non_resident_file; directory_with_index_allocation
dos_name_is_ignored; two_hard_links_give_two_links
sparse_and_compressed_use_compressed_size; alternate_stream_adds_allocated_not_logical
program_compressed_file_is_not_a_link     // reparse tag 0x80000017
junction_and_symlink_are_links            // 0xA0000003, 0xA000000C
cloud_placeholder_is_cloud                // 0x9000001A
extension_record_has_base_id; attribute_list_is_returned
unused_record_is_none; wrong_fixup_is_an_error; four_kilobyte_record
negative_run_offsets_decode
random_and_mutated_buffers_never_panic    // 200_000 seeded cases
```

- [x] **Passo 2:** eseguire i test. Atteso: errore di compilazione.
- [x] **Passo 3:** implementare `record.rs`, senza `unsafe`: ogni lettura controlla i limiti.
- [x] **Passo 4:** rieseguire i test. Atteso: tutti superati.
- [x] **Passo 5:** commit `Parse NTFS file records`, push, CI verde.

### Task 3.2: posizione dell'MFT e piano di lettura

**File:** crea `crates/unhoard-win/src/ntfs/layout.rs`, `crates/unhoard-win/tests/ntfs_layout.rs`.

**Usa:** `parse_record`, `decode_runs`, `Run`. **Produce:**

```rust
pub trait BlockSource: Sync { fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<()>; }
pub struct Geometry { pub bytes_per_cluster: u32, pub bytes_per_record: u32, pub bytes_per_sector: u32, pub mft_start_lcn: u64, pub mft_valid_len: u64 }
pub struct MftLayout { pub runs: Vec<Run>, pub in_use: Vec<u8> } // $MFT:$BITMAP
pub struct ReadChunk { pub disk_offset: u64, pub first_record: u64, pub records: u32 }
pub fn load_layout(source: &dyn BlockSource, geometry: &Geometry) -> Result<MftLayout, ScanError>;
pub fn plan_reads(layout: &MftLayout, geometry: &Geometry) -> Vec<ReadChunk>;
```

Regole del piano di lettura: blocchi di 4 MB al massimo, in ordine di posizione sul disco, allineati al settore fisico; si salta un tratto senza record in uso solo se supera 256 KB. Un record a cavallo di due tratti dell'MFT viene ricomposto.

- [x] **Passo 1:** scrivere i test con un `BlockSource` in memoria:

```rust
contiguous_mft; fragmented_mft_in_disk_order
mft_described_by_extension_records         // $MFT with an attribute list
gap_over_256_kib_is_skipped; small_gap_is_read_through
every_in_use_record_is_covered_exactly_once // 500 seeded random layouts
record_larger_than_cluster_split_across_runs // 4 KiB records, 512-byte clusters
runs_past_the_end_of_volume_are_an_error
```

- [x] **Passo 2:** eseguire i test. Atteso: errore di compilazione.
- [x] **Passo 3:** implementare `layout.rs`.
- [x] **Passo 4:** rieseguire i test. Atteso: tutti superati.
- [x] **Passo 5:** commit `Plan reads of the NTFS file table`, push, CI verde.

### Task 3.3: scansione completa del volume

**File:** crea `crates/unhoard-win/src/ntfs/reader.rs`, `crates/unhoard-win/src/scanner.rs`, `crates/unhoard-win/tests/ntfs_scan.rs`; modifica `cli.rs`.

**Usa:** `plan_reads`, `parse_record`, `TreeBuilder`, `WalkScanner`. **Produce:**

```rust
pub struct NtfsScanner { /* volume root, optional BlockSource for tests */ }  // implements Scanner
pub fn open_volume(root: &str) -> Result<(VolumeSource, Geometry), ScanError>;  // read-only, unbuffered
pub enum Target { Volume(Volume), Folder(PathBuf) }
pub fn choose_scanner(target: &Target) -> Box<dyn Scanner>; // NtfsScanner: whole NTFS volume, elevated, not network; else WalkScanner
```

Un thread legge con 4 richieste in volo; gli altri interpretano e producono blocchi di record; l'unione finale collega i record estesi al record principale. La posizione del registro modifiche si annota prima della prima lettura e finisce in `cursor`. Se il registro è disattivato, `cursor` resta vuoto. Se la lettura veloce fallisce con `Unsupported`, si passa alla scansione per cartelle.

- [x] **Passo 1:** scrivere i test con un volume in memoria:

```rust
small_volume_builds_the_expected_tree
extension_records_are_merged               // size and links spread over three records
corrupt_record_is_skipped_and_counted      // unreadable == 1, others present
read_error_midway_returns_io_error         // no panic, no hang, threads joined
cancel_midway_returns_cancelled
folder_target_uses_walk; non_elevated_uses_walk
```

- [x] **Passo 2:** eseguire i test. Atteso: errore di compilazione.
- [x] **Passo 3:** implementare `reader.rs` e `scanner.rs`; collegare `unhoard scan`. Senza privilegi il comando scrive su stderr `Not elevated: using the slower folder scan`.
- [x] **Passo 4:** rieseguire i test. Atteso: tutti superati.
- [x] **Passo 5:** da terminale amministratore, eseguire `target\release\unhoard.exe scan C: --full --no-save --json`. Atteso: `method` uguale a `file_index`, `unattributed` entro l'1% di `volume_used`. Se è oltre, cercare la causa prima di proseguire.
- [x] **Passo 6:** commit `Scan NTFS volumes from the file table`, push, CI verde.

### Task 3.4: confronto su dischi virtuali nella CI

**File:** crea `crates/unhoard-win/tests/virtual_disk.rs`, `.github/scripts/virtual-disk.ps1`, `.github/workflows/virtual-disk.yml`.

Lo script crea un disco virtuale da 2 GB con `diskpart`, lo formatta e lo scollega alla fine. Si rifiuta di partire se la variabile `GITHUB_ACTIONS` non è `true`. I test hanno `#[ignore]` e leggono l'unità da `UNHOARD_TEST_DRIVE`.

- [x] **Passo 1:** scrivere i test: `index_and_walk_agree_on_ntfs` (5.000 file con nomi multipli, sparsi, compressi, flussi alternativi, giunzioni, un file con 300 nomi: stessi percorsi e stesse dimensioni logiche), `exfat_and_refs_use_walk`, `standard_user_falls_back_to_walk`.
- [x] **Passo 2:** aggiungere il workflow `virtual-disk.yml`, avviato a mano, su `windows-latest`: NTFS con cluster da 4 KB, NTFS con cluster da 64 KB, exFAT, NTFS con cluster da 512 byte e ReFS. Ogni errore fa fallire il job, anche per ReFS.
- [x] **Passo 3:** push. Atteso: job verde. Correggere le differenze nel codice, non nel test.
- [x] **Passo 4:** commit `Compare both scan methods on virtual disks`.

## Fase 4: riapertura veloce

### Task 4.1: lettura delle modifiche

**File:** crea `crates/unhoard-win/src/ntfs/journal.rs`, `crates/unhoard-win/tests/journal.rs`; modifica `reader.rs`.

**Usa:** `Change`, `Tree::apply`, `parse_record`. **Produce:**

```rust
pub struct Cursor { pub journal_id: u64, pub next_usn: i64 } // to_bytes / from_bytes for SnapshotMeta.cursor
pub trait ChangeSource {
    fn journal(&self) -> Result<Option<JournalInfo>, ScanError>;            // id, first_usn, next_usn
    fn changed_since(&self, cursor: &Cursor) -> Result<Vec<u64>, ScanError>; // unique file ids
    fn read_record(&self, file_id: u64) -> Result<Option<OwnedRecord>, ScanError>; // None: gone or reused
}
pub fn refresh_tree(source: &dyn ChangeSource, tree: &mut Tree, meta: &mut SnapshotMeta) -> Result<Refresh, ScanError>;
```

Regole:
- `HistoryLost` se l'identificativo del registro è diverso o `next_usn` salvato è minore di `first_usn`. `TooManyChanges` se i file cambiati superano il 10% dei nodi. In entrambi i casi l'albero non viene toccato.
- Il registro non contiene dimensioni: si rilegge ogni file cambiato, con le estensioni del suo record. Numero di sequenza diverso: il file è stato eliminato.
- A ogni aggiornamento si rileggono anche i 256 file con più spazio allocato, perché un file tenuto aperto può non comparire nel registro.
- Il nuovo `cursor` è la posizione letta prima di rileggere i file.

- [x] **Passo 1:** scrivere i test con un `ChangeSource` finto:

```rust
create_grow_rename_move_delete_match_a_full_scan
reused_record_number_removes_the_old_file
other_journal_id_is_history_lost; trimmed_journal_is_history_lost
eleven_percent_changed_is_too_many
large_open_file_is_updated_without_a_journal_entry
file_changed_during_refresh_is_seen_next_time
failed_refresh_leaves_cursor_unchanged
directory_moved_during_scan_has_no_cycle
```

- [x] **Passo 2:** eseguire i test. Atteso: errore di compilazione.
- [x] **Passo 3:** implementare `journal.rs` e `NtfsScanner::refresh`.
- [x] **Passo 4:** rieseguire i test. Atteso: tutti superati.
- [x] **Passo 5:** commit `Refresh a scan from the change journal`, push, CI verde.

### Task 4.2: salvataggio e ripresa

**File:** modifica `scanner.rs`, `cli.rs`; crea `crates/unhoard-win/tests/store.rs`.

**Produce:**

```rust
pub struct Store { pub dir: PathBuf } // default: %LOCALAPPDATA%\Unhoard\scans
impl Store {
    pub fn load(&self, volume_id: u64) -> Result<(Tree, SnapshotMeta), FullScanReason>;
    pub fn save(&self, tree: &Tree, meta: &SnapshotMeta) -> std::io::Result<()>;
}
pub struct Opened { pub outcome: ScanOutcome, pub full_scan_reason: Option<FullScanReason> }
pub fn open(target: &Target, store: Option<&Store>, force_full: bool, progress: &Progress) -> Result<Opened, ScanError>;
```

Un file per volume, `<volume_id in esadecimale>.unhd`, leggibile solo dall'utente, scritto con nome provvisorio e poi rinominato. Le scansioni di singole cartelle non si salvano. Un salvataggio fallito è un avviso, non un errore.

- [x] **Passo 1:** scrivere i test: `second_open_refreshes_instead_of_scanning`, `corrupt_file_leads_to_full_scan`, `snapshot_of_another_volume_is_ignored`, `failed_scan_keeps_the_previous_file`, `failed_save_still_returns_the_scan`, `file_is_private_to_the_user`.
- [x] **Passo 2:** eseguire i test. Atteso: errore di compilazione.
- [x] **Passo 3:** implementare `Store` e `open`; collegare `--full` e `--no-save`.
- [x] **Passo 4:** rieseguire i test. Atteso: tutti superati.
- [x] **Passo 5:** aggiungere a `virtual_disk.rs` il test `refresh_equals_full_scan_after_10000_changes` e verificarlo nella CI.
- [x] **Passo 6:** commit `Reopen scans from disk`, push, CI verde.

## Fase 5: misura e decisione

### Task 5.1: misure ripetibili

**File:** crea `xtask/{Cargo.toml,src/main.rs,src/bench.rs}`, `docs/bench.md`; modifica `cli.rs`.

`cargo xtask bench <unità>` esegue la build release e riporta le mediane di 6 giri: sola lettura dell'MFT con lo stesso piano (`unhoard bench-read`, comando non documentato nell'aiuto), scansione completa, riapertura senza modifiche, riapertura dopo 10.000 file creati ed eliminati in una propria cartella alla radice del disco misurato, accessibile solo agli amministratori. Aggiunge memoria di picco, byte per elemento e spazio non attribuito.

- [x] **Passo 1:** implementare il comando e provarlo su un'unità, controllando che la cartella temporanea venga rimossa anche in caso di errore.
- [x] **Passo 2:** eseguire `cargo xtask bench C:` da amministratore sul banco di prova e scrivere i risultati in `docs/bench.md`, senza nomi di file o cartelle.
- [x] **Passo 3:** confrontare con gli obiettivi: scansione completa 10 s o meno e al massimo 1,2 volte la sola lettura; riapertura 1 s o meno; 120 byte o meno per elemento; non attribuito entro l'1%.
- [x] **Passo 4:** se un obiettivo manca, individuare con un profilo la parte più lenta, correggerla e ripetere la misura. Riapertura portata sotto il secondo con la PR 35.
- [x] **Passo 5:** commit `Add repeatable scan benchmarks`, push, CI verde.

### Task 5.2: decisione con l'utente

- [x] **Passo 1:** chiedere all'utente se installare TreeSize Free e WizTree per il confronto; in caso affermativo, misurare sullo stesso disco e aggiungere i tempi a `docs/bench.md`.
- [x] **Passo 2:** provare insieme all'utente la scansione senza privilegi (riuscita, con avvisi e cartelle non leggibili contate) e un disco di rete (riuscita). Unità USB e disco meccanico non disponibili: da provare prima della pubblicazione.
- [x] **Passo 3:** presentare i risultati. Tutti e sei gli obiettivi sono raggiunti.
- [x] **Passo 4:** spostare questo piano in `docs/plans/archivio/`.
