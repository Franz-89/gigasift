# Cuore delle azioni: piano di implementazione

- **Obiettivo:** il crate `crates/unhoard-actions`: dice che cosa si può togliere, prepara l'elenco da rivedere, lo esegue tramite un trait e annota tutto in un registro.
- **Autorità:** [documento di progetto](../../superpowers/specs/2026-12-27-unhoard-design.md), sezioni 1-3, 6, 8, 9 e 13; [incarico](../../handoff/mac-actions.md).
- **Dipendenze:** `unhoard-core`, `crc32fast` (già nel workspace, per il registro); `tempfile` nei test.

## Regole comuni

- Solo metodi pubblici di `Tree`. Nessuna ricorsione sulla profondità, nessun panic su dati del disco o del registro, nessun errore perso.
- Nessuna chiamata di sistema, tranne il file del registro. Nessun codice per Windows.
- Costo lineare (con un logaritmo dove si cerca un file per identificativo) nei nodi scelti e nel loro contenuto, anche con dati costruiti apposta: cartelle profonde un milione di livelli, un file con un milione di nomi. Unica eccezione: nell'esecuzione ogni elemento costa anche la lunghezza del suo percorso, che i sistemi limitano.
- I motivi sono dati (`enum`), mai testo da mostrare.
- In dubbio si rifiuta o si salta: mai si elimina.
- Un ramo e una PR per passo verso `initial-development`; revisione di un agente diverso da chi ha scritto; merge solo con la CI verde.

## Decisioni di progetto

- **Il piano prende in prestito l'albero** (`Plan<'t>`): finché esiste, l'albero non può essere aggiornato, quindi i nodi rivisti dall'utente sono gli stessi su cui si agisce. Ciò che sopravvive all'operazione (elementi nel Cestino, elementi messi da parte) non contiene riferimenti all'albero e porta con sé la propria identità.
- **Identificativi inventati:** la scansione per cartelle numera da sé le cartelle, e i file quando il disco non dà identificativi adatti. `Platform::lasting_id` dice se un identificativo dell'albero viene dal disco. Se non viene dal disco, valgono posizione, tipo, dimensione, data e contenuto.
- **Cosa si controlla:** per un file identificativo, tipo, dimensione e data; per un collegamento identificativo e tipo; per una cartella identificativo, tipo e *tutto il contenuto*. Un elemento nuovo, mai visto dalla scansione o cambiato dentro la cartella fa saltare la cartella intera. Un elemento sparito da dentro non la ferma: si elimina meno di quanto approvato, mai di più. La data delle cartelle non si confronta, perché cambia da sola.
- **Eliminazione definitiva di una cartella:** prima il controllo completo, poi l'eliminazione voce per voce; ogni voce è approvata di nuovo dal crate appena prima di sparire. Ciò che non è approvato resta, con le cartelle che lo contengono.
- **L'eliminazione definitiva riguarda solo** gli elementi messi da parte da un'operazione e quelli che la stessa operazione ha messo nel Cestino. Non esiste una funzione che la chieda per una selezione qualsiasi. Serve sempre un valore `Irrevocable`, consumato a ogni uso, che si crea solo dichiarando la conferma dell'utente.
- **Cestino pieno:** Windows fa posto eliminando le voci più vecchie senza dirlo. Anche questo è un motivo per mettere da parte l'elemento (`NoBin::Full`).
- **Cartella scelta dentro un'altra:** assorbita dalla più esterna. Eccezione: dentro una cartella da comprimere, ciò che va nel Cestino resta un elemento a sé e viene prima, come prevede la sezione 9 (prima i file rigenerabili, poi lo zip di ciò che resta).

## Passo A. Protezioni (`actions-protections`)

```rust
pub struct Place { pub node: NodeId, pub kind: PlaceKind }
pub enum PlaceKind {
    Locked,        // with everything below
    RootOnly,      // the folder itself; its content is free
    Program,       // registered program, with everything below: points to its uninstaller
    OtherProfile,  // with everything below
    OwnData,       // Unhoard's data, with everything below
    Synced,        // allowed with a warning, with everything below
    FreeInside,    // exception: the content is free, the folder itself is not
    Free,          // exception: the folder and its content are free
}
pub struct UnknownPlace(pub Place);
impl<'t> Guard<'t> {
    pub fn new(tree: &'t Tree, places: &[Place]) -> Result<Self, UnknownPlace>;
    pub fn verdict(&self, node: NodeId) -> Verdict;   // constant time
}
pub enum Verdict { Allowed, Warned(Warning), Refused(Refusal) }
pub enum Warning { InSynced(NodeId), HoldsSynced(NodeId) }
pub enum Refusal { NotInTree, Root, Unplaced, Protected(Place), Holds(Place), ListedTwice }
```

- Un luogo che non è nell'albero è un errore: una protezione non si perde in silenzio.
- Anche un luogo su un nodo senza posizione è un errore, di qualsiasi tipo: non proteggerebbe nulla di ciò che gli sta intorno.
- Cartella elencata due volte (spostata durante la scansione): tutti i suoi nomi, tutto il loro contenuto e le cartelle che li contengono sono rifiutati con `ListedTwice`, dopo le protezioni e prima degli avvisi. Una protezione su un nome vale per tutti, così viene riportata come motivo.
- Le eccezioni tolgono solo `Locked` e `Program` che stanno sopra di loro, mai `OtherProfile` e `OwnData`. Un luogo protetto dentro un'eccezione torna protetto. Sullo stesso nodo la protezione vince sull'eccezione.
- `Holds` vale per ogni antenato di un luogo di qualsiasi tipo, tranne `Synced` e `Free`. `FreeInside` conta, perché la cartella stessa resta protetta.
- Un luogo sulla radice dell'albero vale per tutto il contenuto: serve quando la scansione parte da dentro un luogo protetto.
- Con più motivi si riporta sempre lo stesso, in quest'ordine: `OwnData`, `Locked`, `OtherProfile`, `Program`, `RootOnly`, `FreeInside`. `Holds` a parità di tipo riporta il primo dell'elenco ricevuto.
- Il verdetto riguarda le azioni che tolgono l'elemento; la compressione sul posto avrà regole sue.

- [x] Crate nuovo nel workspace e in `parts-macos.yml`
- [x] `Guard` con test: ogni tipo sul nodo, sul contenuto e sugli antenati; eccezioni e protezioni annidate; radice, nodo senza posizione, nodo inesistente; un milione di nodi in profondità e in larghezza
- [x] Revisione, CI verde, merge

## Passo B. Piano delle operazioni (`actions-plan`)

```rust
pub struct Request { pub node: NodeId, pub choice: Choice }
pub enum Choice { Recycle, Zip { archive: u64 } }        // expected size of the archive
pub enum Action { Recycle, Zip { archive: u64 } }
impl<'t> Plan<'t> {
    pub fn new(guard: &Guard<'t>, requests: &[Request]) -> Self;
    pub fn items(&self) -> &[Item];
    pub fn refused(&self) -> &[Refused];     // node and Reason
    pub fn included(&self) -> &[Included];   // node and the item that already covers it
    pub fn shared(&self) -> &[Shared];
    pub fn space(&self) -> u64;
}
pub struct Item { node, action, space, logical, entries, warnings, after }
pub enum ItemWarning { Guard(Warning), CloudPlaceholder }
pub struct Refused { pub node: NodeId, pub reason: Reason }
pub struct Included { pub node: NodeId, pub item: usize }   // index in items()
pub enum Reason { Guard(Refusal), Conflict, CannotZip(NoZip) }   // Conflict: both actions asked for one node
pub enum NoZip { NotAFolder, Link, SeveralNames, Cloud }
pub struct Shared { pub allocated: u64, pub items: Vec<usize> }
```

- `space` è lo spazio allocato che l'elemento libera da solo quando sparisce davvero. Un file con più nomi conta solo se tutti i nomi sono nella selezione; se sono divisi tra più elementi sta in `Shared`, e conta quando sono spariti tutti.
- `logical` è quanto va nel Cestino: la dimensione logica di ogni nodo dell'elemento, anche se altri nomi di un file restano fuori. Un file conta una volta per elemento: se è diviso tra più elementi compare in ciascuno.
- Il totale è lo spazio lordo (elementi più `Shared`) meno la somma di tutti gli archivi previsti, mai sotto zero: un archivio più grande della sua cartella occupa spazio davvero. Le somme si fermano a `u64::MAX`. `Choice::Zip.archive` è la dimensione senza ciò che è annidato per il Cestino.
- **Zip impossibile:** non si pianifica (`CannotZip`, primo motivo nell'ordine di `NoZip`). Si giudica su ciò che lo zip conterrebbe, zip inclusi compresi, ciò che va prima nel Cestino escluso. Uno zip rifiutato non copre nulla: i Cestino sotto restano elementi propri, gli zip sotto si giudicano da soli. Solo gli elementi per il Cestino hanno `CloudPlaceholder` o compaiono in `Shared`.
- **Conflitto dentro un elemento:** è `Included`; `Conflict` resta quando nulla sopra lo copre, e in ogni caso non copre nulla.
- **`after`:** per uno zip, gli elementi tolti direttamente da esso, che devono essere spariti prima di crearlo.
- Un nodo `Included` può avere una scelta diversa da ciò che succede (uno zip dentro una cartella da eliminare non lascia archivio): l'interfaccia deve mostrarlo.
- Un file con un nome fuori dalla cartella scansionata sembra avere un nome in meno: la stima può risultare troppo alta.
- Non esiste `Action::DeleteForGood`: nessuna richiesta lo crea.
- Avvisi: quelli delle protezioni e `CloudPlaceholder`, se dentro ci sono file che stanno solo nel cloud.
- Ordine: prima il Cestino, poi gli zip, ciascuno nell'ordine della richiesta.
- La compressione sul posto si aggancerà con una nuova voce di `Choice` e `Action`.

- [x] `Plan` con test: cartella e contenuto, doppioni, richieste in conflitto, zip con dentro elementi da eliminare, nomi aggiuntivi dentro, fuori e divisi, collegamenti, avvisi, rifiuti, somme al limite
- [x] Un milione di nodi scelti in larghezza e in profondità, un file con moltissimi nomi: tempo lineare
- [x] Revisione, CI verde, merge

## Passo C1. Esecuzione nel Cestino (`actions-run`)

```rust
pub trait Platform {
    type Held;      // an opened item: what is checked is what is acted on
    type Receipt;   // finds again, with certainty, one item this operation put in the Bin
    fn lasting_id(&self, file_id: u64) -> bool;
    fn open(&self, path: &[&[u8]]) -> Result<Self::Held, Failure>;
    fn state(&self, held: &Self::Held) -> Result<State, Failure>;
    fn contents(&self, held: &Self::Held, visit: &mut dyn FnMut(&Entry<'_>) -> ControlFlow<()>) -> Result<(), Failure>;
    fn bin_accepts(&self, held: &Self::Held, size: &Size) -> Result<(), NoBin>;
    fn recycle(&self, held: Self::Held) -> Result<Option<Self::Receipt>, RecycleError>;
}
pub struct State { pub file_id: u64, pub kind: Kind, pub logical: u64, pub modified: i64, pub cloud: bool }
pub enum Kind { File, Directory, Link }
pub struct Entry<'a> { pub folder: u64, pub name: &'a [u8], pub state: State }  // folder: 0 is the item, n the n-th entry of this walk
pub struct Size { pub logical: u64, pub entries: u64, pub longest: u64, pub cloud: bool }       // longest: relative path in bytes, never less than in UTF-16 units
pub enum NoBin { Disabled, TooLarge, Full, PathTooLong, Unsupported, CloudOnly, Unknown }
pub enum Failure { Missing, InUse, Denied, Other(String) }
pub enum RecycleError { NoBin(NoBin), Failed(Failure) }

pub trait Ledger {   // step D writes it to a file
    fn intend(&mut self, intent: &Intent<'_>) -> io::Result<Ticket>;
    fn settle(&mut self, ticket: Ticket, ending: &Ending) -> io::Result<()>;
}
pub type Before<'a> = dyn FnMut(&Item) -> Result<Prepared, Box<dyn Error + Send + Sync>> + 'a;
pub struct Prepared { pub written: u64 }   // size of the archive just made; zero for a plain check
pub fn run<P: Platform>(plan: &Plan<'_>, platform: &P, before: &mut Before<'_>, ledger: &mut dyn Ledger, progress: &Progress) -> Outcome<P::Receipt>;
```

- **Un elemento alla volta:** intenzione nel registro → per gli zip, prima una prova completa (apertura, stato, contenuto, Cestino), così non si crea un archivio inutile → `before` → apertura, stato, contenuto, Cestino → `recycle` → esito nel registro.
- `before` viene sempre prima dell'ultimo controllo: può durare a lungo, e il controllo deve essere l'ultima cosa prima di agire.
- `recycle` non elimina mai in modo definitivo, nemmeno voci più vecchie del Cestino: se non può, restituisce `NoBin` e l'elemento è messo da parte.
- **Zip e Cestino non disponibile:** l'originale resta dov'è ed è saltato, non messo da parte. Metterlo da parte offrirebbe di eliminare per sempre una cartella che l'utente voleva conservare in un archivio.
- **Zip con elementi da togliere prima** (`Item::after`): se uno di questi non è finito nel Cestino, lo zip è saltato, perché l'utente ha approvato l'archivio di ciò che resta.
- Contenuto: ogni voce si riconosce dal percorso relativo, con un'impronta a 64 bit dalla chiave casuale per ogni esecuzione.
- L'annullamento vale tra un elemento e l'altro e durante il controllo del contenuto, mai durante un'azione.
- Registro: se l'intenzione non si scrive l'elemento non si tocca e l'operazione si ferma; se non si scrive l'esito l'operazione si ferma dopo quell'elemento e lo dice.
- Lo stato di un elemento non porta dati: ciò che è nel Cestino è in `Outcome::bin` (`Binned`, che si consegna intero a `free_now` e non prende in prestito l'albero), ciò che è stato messo da parte in `Outcome::set_aside`.
- L'esito tiene separati spazio nel Cestino e byte scritti negli archivi, e contiene le `Change` per l'albero e i nodi da rileggere, quando non si sa che cosa è rimasto.
- Chiamate sullo stesso `Held`: `open`, `state`, per le cartelle un `contents` completo, `bin_accepts`, `recycle`; il `Held` può essere lasciato in qualsiasi punto.
- `open` vuole ogni componente sotto la radice uguale al nome sul disco, maiuscole comprese, e la radice deve essere ancora quella scansionata. `state` legge dall'elemento aperto; `contents` può usare gli elenchi delle cartelle, che per file con più nomi o aperti in scrittura possono essere in ritardo.
- Se il sistema agisce solo per percorso, `recycle` blocca le cartelle intorno (l'elemento non si può, lo spostamento è una rinomina), riduce al minimo il tempo dall'ultimo controllo, controlla cosa è arrivato nel Cestino e, se non è quello, lo rimette a posto. Un suo errore può lasciare lo stato ignoto. Lo spazio del Cestino si giudica con un margine.
- `State::cloud` vale per ciò che adesso non è sul disco, e leggerlo lo scaricherebbe: non è il `Flags::CLOUD` della scansione. È un cambiamento solo se la scansione non lo segnava; per il Cestino serve `NoBin::CloudOnly`, a meno che finisca di sicuro nel Cestino locale (`Size::cloud` lo segnala).
- Un file senza identificativo del disco e senza data nota conta come cambiato.
- Due voci con lo stesso nome nell'albero, all'elemento o a una cartella che lo contiene: `Ambiguous`, perché un nodo protetto potrebbe avere un doppione.
- L'annullamento si ricontrolla dopo `before` e subito prima di `recycle`; non sostituisce un arresto per il registro.
- Ogni elemento raggiunto va nel registro, anche `NotCleared`.
- `rescan` contiene percorsi (`Tree::apply` non conserva i nodi): si rilegge ciò che c'è lì, o la cartella più vicina che esiste ancora se non c'è nulla, e la cartella di uno zip con `written` diverso da zero. `in_bin` è una stima dalla scansione.

- [x] Disco simulato condiviso dai test, con Cestino, elementi scambiati, errori e chiamate annotate
- [x] `run`: elemento cambiato, sostituito, sparito, diventato collegamento; contenuto nuovo, cambiato, sparito; identificativi inventati; file in uso; Cestino disattivato, elemento troppo grande, Cestino pieno, percorso troppo lungo; `before` che fallisce; zip con elementi da togliere prima; annullamento ed errore a metà; registro non scrivibile all'inizio e a metà
- [x] Modifiche per l'albero: l'albero aggiornato è uguale a una scansione nuova, anche con file a più nomi
- [x] Un milione di elementi e una cartella con un milione di voci: tempo lineare
- [x] Revisione, CI verde, merge

## Passo C2. Eliminazione definitiva (`actions-final`)

```rust
// Platform also gets:
fn open_recycled(&self, receipt: &Self::Receipt) -> Result<Self::Held, Failure>;
fn delete(&self, held: Self::Held, approve: &mut dyn FnMut(&Entry<'_>) -> bool) -> Result<Deletion, Failure>;
pub enum Deletion { Whole, Partial { left: u64 } }

pub struct Irrevocable { .. }   // Irrevocable::confirmed_by_user(), consumed by each use
pub fn review_set_aside<'t, P: Platform>(guard: &Guard<'t>, items: &[SetAside], platform: &P) -> FinalPlan<'t>;
pub fn delete_for_good<P: Platform>(plan: FinalPlan<'_>, consent: Irrevocable, platform, before, ledger, progress) -> Outcome<P::Receipt>;
pub type Check<'a, R> = dyn FnMut(&InBin<R>) -> Result<(), Box<dyn Error + Send + Sync>> + 'a;
pub fn free_now<P: Platform>(bin: Binned<P::Receipt>, consent: Irrevocable, platform, check, ledger, progress) -> Freed<P::Receipt>;
```

- `review_set_aside` ritrova gli elementi nell'albero aggiornato per percorso e identità, li ricontrolla con le protezioni e dà i numeri di adesso: l'utente conferma quelli.
- Una cartella deve contenere ciò che conteneva sul disco all'ultimo controllo (percorsi, tipi, dimensione e data dei file, identificativi duraturi); altrimenti è `Loss::Changed` e si seleziona di nuovo. Se l'albero ha ancora ciò che allora era già sparito, va prima aggiornato. Per questo una cartella messa da parte con meno voci di quelle dell'albero è anche in `Outcome::rescan`.
- Un elemento messo da parte per `NoBin::CloudOnly` ha l'avviso `CloudPlaceholder` sull'elemento che lo copre.
- Nel registro `free_now` usa `Action::DeleteFromBin` (il percorso è quello di prima del Cestino).
- Prima il controllo completo, poi `delete`, che chiede l'approvazione di ogni voce appena prima di eliminarla: una cartella prima del suo contenuto. Ciò che non è approvato resta, con le cartelle che lo contengono.
- `FinalPlan` mostra elementi (azione `DeleteForGood`, che nessuna richiesta può chiedere), rifiutati, inclusi, spazio e, a parte, quelli non più trovati o cambiati.
- Il file o collegamento scelto non passa da `approve`: da `state` in poi la piattaforma deve impedire che venga scritto, o rifiutare l'eliminazione.
- La numerazione delle cartelle in `delete` conta le chiamate ad `approve`, anche quelle rifiutate.
- L'annullamento non interrompe l'eliminazione di un elemento già iniziata.
- `delete`: la sola lettura non la ferma (si toglie sulla voce aperta, subito prima); un file cambiato dopo `state` dà `Failure::Other`; una voce di stato illeggibile non passa da `approve` e conta in `left`.
- Nel Cestino la scheda accanto al contenuto (posizione originale) va per ultima, solo se il contenuto è sparito del tutto. Un Cestino o un volume irraggiungibile non è `Missing`.
- Lo spazio stimato è troppo alto se un altro nome di un file è fuori dalla cartella scansionata o già nel Cestino.
- `before` di `delete_for_good` ricontrolla la copia da tenere di un duplicato; i nodi degli elementi sono quelli dell'albero del `FinalPlan`.
- Un'eliminazione a metà (`Partial`) non conta come spazio liberato; dopo, nel Cestino, l'elemento non è più quello spostato e `free_now` non lo tocca.
- Dell'elemento nel Cestino resta il riassunto del contenuto preso subito prima dello spostamento. `free_now` lo ricalcola nel Cestino e salta l'elemento se è diverso o se il Cestino non lo riconosce con certezza.
- Il riassunto non guarda dimensioni e date di cartelle e collegamenti, che cambiano da sole (vale anche per l'elemento stesso); si accorge invece di ciò che è diventato solo cloud.
- Un elemento eliminato a metà resta nel Cestino: si toglie solo svuotandolo.
- Durante l'eliminazione definitiva lo stato di ogni voce si legge dalla voce aperta, mai dall'elenco della cartella.

- [x] `review_set_aside` e `delete_for_good`: solo ciò che è stato messo da parte e confermato; albero aggiornato nel frattempo; contenuto comparso durante l'eliminazione resta
- [x] `free_now`: non tocca ciò che era già nel Cestino, elementi ripristinati, eliminati di nuovo o cambiati
- [x] Prove su cartelle temporanee vere, con una `Platform` di prova che ha un Cestino finto
- [x] Revisione, CI verde, merge

## Passo D. Registro (`actions-journal`)

```rust
impl Journal {   // implements Ledger
    pub fn open(path: &Path, limit: u64) -> io::Result<Self>;
}
pub fn read_journal(path: &Path) -> io::Result<History>;
pub struct History { pub operations: Vec<Logged>, pub damaged: u64 }
pub struct Logged { started, ended: Option<i64>, path: Vec<Vec<u8>>, action, size, ending: Option<Ending> }  // None: interrupted
```

- Una riga di testo per intenzione e una per esito, ciascuna con il proprio CRC32. I byte che non sono testo leggibile sono scritti come `%XX`: il percorso torna identico.
- L'intenzione arriva al file prima di agire. Su disco fisico (`sync_data`) la si forza sempre per le eliminazioni definitive e per gli zip (creare l'archivio può durare minuti); per il Cestino alla prima voce e poi al più una volta ogni 250 ms, perché lì l'elemento si può recuperare.
- Se l'ultima riga è tronca, chi riapre il file va a capo prima di scrivere. Le righe rovinate si contano e si saltano; un `\r` in fondo a una riga si ignora.
- Un `Journal` per ogni operazione, non uno per tutta la vita dell'applicazione. Prima di ogni riga, se il file al percorso non c'è più o ha una lunghezza diversa da quello aperto, si riapre (o si ricrea) quello al percorso.
- Il registro è quello del percorso canonico: blocco, `.new` e rinomina stanno lì, anche se si è passati da un collegamento. `.new` prende i permessi del registro prima di essere scritto.
- Percorso vuoto e numeri di voce esauriti sono un errore.
- Si presume che su Windows forzare il file nuovo renda duratura la rinomina: da verificare lì.
- Oltre il limite restano le voci più nuove, fino a metà del limite, più quella in corso (solo l'ultima intenzione), scritte in un file accanto che poi prende il nome del registro. Un'intenzione e il suo esito restano o spariscono insieme. Si guardano solo gli ultimi due limiti di byte; il limite sensato è di almeno qualche centinaio di KB. Se l'accorciamento non riesce il registro resta com'è e si riprova più avanti.
- Gli esiti si rileggono come `Ending`; il testo del sistema o del controllo (al più 4096 byte) è dentro `Failure::Other` e `Skip::Refused`. Righe oltre 4 MiB non si scrivono né si leggono.
- Un solo programma alla volta scrive nel registro, con un file di blocco accanto: se è occupato, l'operazione non parte.

- [x] Formato e lettura: percorsi non Unicode, riga tronca, riga rovinata, byte qualsiasi, voce interrotta
- [x] Scrittura: file non scrivibile, blocco, limite, accorciamento interrotto
- [x] Operazione completa con registro vero, disco simulato e interruzione a metà
- [x] Esempio completo nella documentazione del crate
- [x] Test su macOS con `parts-macos.yml`; piano in `docs/plans/archivio/`; descrizione della PR con funzioni, decisioni, punti aperti e garanzie richieste a Windows
- [x] Revisione, CI verde, merge
