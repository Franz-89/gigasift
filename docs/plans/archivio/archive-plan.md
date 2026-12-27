# Archivi zip: piano di implementazione

- **Obiettivo:** stimare quanto si risparmia comprimendo una cartella, creare un `.zip` accanto e verificarlo per intero prima di dargli il nome finale. Gli originali non vengono mai modificati né eliminati.
- **Autorità:** [documento di progetto](../../superpowers/specs/2026-12-27-unhoard-design.md), sezione 8 "Zip" e "Protezioni"; [incarico](../../handoff/second-agent.md), parte B.
- **Stima parziale:** `estimate_without` stima una cartella senza le sottocartelle da eliminare prima; l'elenco parziale non è raggiungibile, così `create` archivia sempre tutto.
- **Dipendenze:** `unhoard-core` (per `Progress`), `zip` con il solo deflate in Rust, `crc32fast`; `tempfile` nei test.

## Regole comuni

- Si usa `std::fs`. I fatti che `std` non conosce arrivano da `Platform`, fornito da chi chiama. L'unico `cfg(windows)` ammesso è la modalità di condivisione in apertura.
- Percorsi assoluti: `std` gestisce così quelli oltre 260 caratteri su Windows.
- Nessuna ricorsione, nessun panic su dati del disco, nessun errore perso.
- In ogni errore il file provvisorio viene rimosso; se non si riesce, l'errore ne riporta il percorso.

## Contratto

```rust
pub trait Platform: Sync {
    fn facts(&self, path: &Path, metadata: &Metadata) -> io::Result<Facts>;
    fn free_space(&self, folder: &Path) -> io::Result<u64>;
    /// Seconds to add to UTC to get the local time at that moment: zip dates are local.
    fn utc_offset(&self, unix_seconds: i64) -> i32;
    /// One atomic call that fails if `to` exists.
    fn rename_new(&self, from: &Path, to: &Path) -> io::Result<()>;
}
pub struct Facts { pub names: u64, pub link: bool, pub encrypted: bool, pub cloud: bool, pub extra_streams: bool, pub changed: i64 }

pub fn survey(folder: &Path, platform, progress) -> Result<Survey, Error>   // Error::Refused(Refusals)
pub fn estimate(survey: &Survey, progress) -> Result<Estimate, Error>       // expected archive size and saving
pub fn create(survey: &Survey, estimate: &Estimate, options: &Options, platform, progress) -> Result<Archive, Error>
```

- `Survey`: elenco ordinato di file e cartelle con percorso relativo, dimensione, data, `changed`; totali. Campi leggibili solo tramite metodi.
- `Refusals`: i primi 100 rifiuti con percorso e motivo, e il numero totale.
- `Error`: `Refused`, `Cancelled`, `InUse(path)`, `Changed(path)`, `NoSpace { needed, free }`, `DiskFull`, `Exists(path)`, `Corrupt(path)`, `Io { path, source }`; ognuno può indicare il file provvisorio rimasto.
- `Archive`: percorso finale, dimensione, numero di elementi.

## Decisioni

- **Contenuto:** la cartella stessa è il primo livello dell'archivio, come fa Windows. Cartelle vuote e date di file e cartelle comprese.
- **Nome:** `<cartella>.zip`; se esiste già, `Exists`: il nome alternativo lo sceglie chi chiama tramite `Options`.
- **Nome provvisorio:** accanto alla cartella, creato solo se non esiste, con estensione diversa da `.zip`.
- **Nome finale:** con `Platform::rename_new`, un'unica chiamata di sistema che fallisce se il nome esiste. Chi chiama la fornisce, perché `std` non la offre.
- **Rifiuti in più:** nomi che un altro programma estrarrebbe diversi (`\`, spazio o punto finale, due nomi uguali a meno di maiuscole), elementi che non sono file né cartelle, flussi alternativi segnalati da chi chiama.
- **Spazio:** servono la dimensione prevista con un margine e una riserva, ricontrollata durante la scrittura, così il disco non si riempie mai del tutto.
- **Date:** ora locale nel campo standard e UTC nel campo esteso; quelle fuori dal formato vengono portate al limite più vicino.
- **Verifica:** l'archivio si chiude, si riapre e si rilegge per intero; elenco, dimensioni, date e checksum si confrontano con quelli calcolati leggendo gli originali. Poi la cartella si elenca di nuovo: qualsiasi differenza annulla tutto.

## Fase 1: esame e stima

### Task 1.1: esame della cartella

- [x] Elenco con dimensioni e date, cartelle vuote comprese, senza ricorsione
- [x] Rifiuti motivati: collegamenti, più nomi, cifrati, cloud, flussi alternativi, nomi non Unicode, nomi ambigui, elementi speciali
- [x] Il collegamento non viene seguito e il segnaposto cloud non viene aperto
- [x] Annullamento

### Task 1.2: stima del risparmio

- [x] Campioni limitati, in posizioni ripetibili sparse su tutti i byte, quindi in proporzione alla dimensione dei file
- [x] Testo: risparmio alto; dati casuali: risparmio nullo, mai negativo
- [x] Risultato ripetibile e quantità letta limitata

## Fase 2: archivio

### Task 2.1: scrittura

- [x] Zip leggibile da altri programmi, con nomi Unicode, cartelle vuote e date
- [x] Controllo dello spazio prima e durante la scrittura
- [x] Disco pieno, file in uso, file cambiato, annullamento: provvisorio rimosso, originali intatti

### Task 2.2: verifica, nome finale e consegna

- [x] Archivio alterato in un byte: rifiutato
- [x] File aggiunto, tolto o cambiato durante l'operazione: rifiutato
- [x] Nome finale già presente: mai sovrascritto, neppure se compare durante l'operazione
- [x] Percorsi oltre 260 caratteri
- [x] Singolo file oltre 4 GB e oltre 65.535 elementi, in un test avviato a mano
- [x] Test verdi su Windows (CI) e macOS (workflow a mano)
- [x] Piano spostato in `docs/plans/archivio/`
