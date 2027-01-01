# Decisions taken while building the scan engine

What the design and the plan left open, in the order it was decided, each with what it costs if it
was wrong. A later decision that narrows or replaces an earlier one says so.

For the parts that delete, R24 and R62 matter most: a saved scan is not proof of anything, so the
real file has to be looked at again before it is touched.

- **R1** the file_id index may keep a small unsorted overlay merged on demand — keeps memory low and apply fast — cost: rework inside tree.rs.
- **R2** task 3.3 creates ntfs/journal.rs with Cursor and to_bytes/from_bytes only; 4.1 extends it — cost: none.
- **R3** until 4.2, --full and --no-save are accepted and full_scan_reason is "requested" with --full, else "not_supported" — cost: small CLI change in 4.2.
- **R4** for record 8 ($BadClus) allocated counts only non-sparse runs; test bad_clusters_stream_is_not_counted added to 3.1 — cost: total off by a volume size if missed.
- **R5** rust-toolchain.toml lists x86_64-pc-windows-msvc, aarch64-pc-windows-msvc and aarch64-apple-darwin — cost: none.
- **R6** 3.4 commits first, pushes, and fixes with further commits until CI is green — cost: none.
- **R7** cargo-nextest is not installed locally: run `cargo test` locally, nextest in CI — cost: none.
- **R8** while the hosted tests were not available, the local checks (formatting, clippy, tests, macOS check, ARM64 build) replaced them — cost if wrong: macOS failures surface later. No longer in force.
- **R9** (I6) memory budget = at most 96 bytes per entry excluding name bytes, i.e. 120 with 24-byte names; plan constraint clarified — lossless names cannot have a fixed cap — cost: more memory on disks with long names.
- **R10** (I7, I8 plan-mandated) macOS tests run on every push that is not docs-only; change detection removed — the repo is public, minutes are free, and later runs then cover earlier ones — cost: none.
- **R11** (I9 plan-mandated) the hook checks staged content and refuses the commit instead of reformatting and re-staging files — cost: one manual cargo fmt.
- **R12** (I4) totals saturate at u64::MAX, documented as "at least"; updates recompute from children, never subtract — cost: none in practice.
- **R13** Windows CI only when code or build inputs change; macOS core tests in their own workflow, only when core or its build inputs change; ARM64 build and virtual-disk tests only by hand, once at the end of a phase. Agents do not wait for CI; the controller checks results before the next review and requires green at the end of each phase — cost: a CI-only failure is found a little later.
- **R14** pull requests target initial-development and are squashed after a clean review (amended by R18).
- **R15** the tasks were built in waves, independent ones in parallel — cost: none.
- **R16** (I6, clarifies R9) the 96-byte budget is for a real mix, at least 5 files per directory; a tree of directories only stays within 112 bytes plus names — cost: a few MB on unusual disks.
- **R17** (I1) the scan root is what the user chose, so it never carries LINK and always accepts children; all other links stay leaves — cost: none.
- **R18** PRs whose branch others build on use a merge commit instead of squash (amends R14) — cost: none.
- **R19** two points of the tree were closed before the usual number of review rounds, because neither can happen on a real disk: a root name above 4 GiB loses bytes, and a million orphan directories use 124 bytes per entry — cost if wrong: slightly more memory on a damaged disk.
- **R20** (replaces R4) the $Bad stream of record 8 contributes 0 allocated bytes and its size is never read; real bad clusters show up as unattributed space — the parser has no volume geometry and any estimate can be wrong by a whole disk — cost: a few KB unattributed on a failing disk.
- **R21** a $FILE_NAME that is empty or contains NUL, "/" or "\" makes the record an error, counted as unreadable, never a link — such a path could name a different file — cost: an exotic file is missing from the tree but counted.
- **R22** embed-manifest stays as a build dependency: it does not reach the binary — cost: none.
- **R23** list_volumes keeps its signature; a second function also returns the volumes left out with a reason, and the command line warns on stderr — cost: none.
- **R24** a saved scan with a name that is ".", "..", empty or contains NUL or "/" below the root is Corrupt; "\" is legal on macOS, so gigasift-win must refuse it before any action on a path — cost if wrong: one unnecessary full scan.
- **R25** the cursor limit is 64 KiB, documented as a public constant; journal cursors are tens of bytes — cost: none.
- **R26** callers share a running network probe and wait for it with their own limit, so that a healthy drive does not look dead to a second caller — cost: none.
- **R27** Set without names counts in skipped(), which only grows — matches the builder — cost: the count can exceed the files missing now.
- **R28** read alignment follows the logical sector size — Windows requires only that for unbuffered I/O; reads are 4 MiB anyway — cost if wrong: slower reads at chunk edges.
- **R29** split records go in a separate list read after the chunks, not in disk order — they exist only when clusters are smaller than a record — cost: a few extra seeks on rare volumes.
- **R30** a volume with more than u32::MAX records is refused with an error — the tree has 32-bit indices — cost: such a volume uses the folder scan.
- **R31** "exactly once" is about the plan; the bootstrap may read record 0 and extension records again — cost: a few KB.
- **R32** with several separate records for one file id, TreeBuilder::finish gives the size to the smallest path; a single record with several links keeps its first link — folder sizes must not change between scans, and incremental updates rely on link order — cost: the two scan methods may credit different folders.
- **R33** cloud folders that would be fetched on opening are not opened and count as cloud with nothing local — never cause a download — cost: their contents are not listed.
- **R34** (replaces the id counter) on NTFS the lower 64 bits of the id are the file id — saves the map, about 50 bytes per file — cost: none.
- **R35** names refused by save are left out by the builder and by apply, counted in skipped() — one odd entry must not prevent saving — cost: such an entry is missing from the tree but counted.
- **R36** load has no overall memory budget: counts are checked against each other and vectors grow fallibly as data arrives, so memory follows the file size; the caller (Task 4.1) checks the file size first — cost: none.
- **R37** the instance in an attribute list entry is ignored; an entry must match exactly one attribute by type, name and starting VCN — the field is reserved and zero for continuations, so checking it can refuse healthy disks — cost: a damaged list whose only error is the instance is accepted, with the only extent that fits.
- **R38** a failed read is retried in smaller pieces; records that stay unreadable count in unreadable and the scan goes on, while a device that is gone or a failure in the layout ends it — cost: slow scans on failing disks.
- **R39** workers that both read and parse replace "one reading thread, others parse" — measured at the disk's limit — cost: none.
- **R40** files spread over several records are published only when list and extensions agree; otherwise read again, then base alone and counted — a file changing during the scan must not be counted twice — cost: rare files incomplete but reported.
- **R41** no second pass for extension-heavy volumes; compact state, groups released when complete — cost: more memory on unusual volumes.
- **R42** (completes R32) hard links may credit different folders in the two methods; documented, not changed.
- **R43** after a refresh the scan is saved again only when more than 1% of the entries changed or the saved file is over 6 hours old — the old file with its cursor stays valid, and saving would cost a quarter of a second at every opening — cost: the next refresh reads a few more records.
- **R44** volume id 0 or a volume that is not refreshed (folder scan) is not saved, since folder ids are invented and nothing could be refreshed — cost: such volumes are always scanned in full.
- **R45** a file whose records stay inconsistent during a refresh keeps its old entry (or the base alone when new) and the cursor is not advanced if the journal named it — a full scan for one odd file would remove the fast reopening — cost: some changes are read twice, one stale size until the next refresh.
- **R46** an extension its base does not name leaves a consistent base whole, is reported apart and counted — otherwise the result would depend on the order of reading — cost: none known.
- **R47** links above the Gigasift folder are allowed when they lead to a local volume; Gigasift, scans and the file must be real and owned by user, SYSTEM or Administrators; work goes through the final path — people move AppData with junctions — cost: an unprivileged program can still choose which local folder holds the saved scan.
- **R48** JSON is complete and printed before saving, without the save time.
- **R49** disk tests write only on the volume whose GUID path the CI script passes, and only on a hosted runner — a label could match a person's disk — cost: the tests cannot be run by hand on a local virtual disk.
- **R50** the race on a link above Gigasift swapped for a server path is accepted — needs an attacker already running as the same user and NtCreateFile to close — cost: an outgoing connection in that case.
- **R51** the store works relative to checked directory handles (NtCreateFile with RootDirectory) — ends the whole class of check-then-use findings — cost: a little more low-level code; replacing a file the same user puts at our own name in the last instant is accepted.
- **R52** (extends R45) a damaged base record also keeps its old entry; pauses for new readings add up to at most 1 s per refresh, beyond the limits a full scan is asked for — cost: an entry of a file that is really gone may stay until its record can be read.
- **R53** when two names of one id report different sizes or times, ask the file itself; a single name met in the scan stays as it is, documented — cost: one query for each file whose names disagree. Then change the assertion in virtual_disk.rs.
- **R54** no "ReFS not available" branch, every failure fails the job — the hosted image supports ReFS and an untested branch could hide a failure — cost: a red job if GitHub drops ReFS.
- **R55** an unnamed extension of a file in the tree brings bytes when the file's streams are known and disjoint (author's decision 1) — the clusters are in use and belong to nobody else — cost: none known.
- **R56** two unnamed extensions claiming one stream may count twice in a refresh — damaged volumes only, corrected by the next full scan — cost: a wrong total there until then.
- **R57** the refresh reads in rounds, then settles whole groups once with the full scan's code — deciding while reading is the common cause of the findings of three rounds — cost: a rewrite of part of journal.rs; R56 may no longer be needed.
- **R58** when no name of a hard-linked file can be opened, the values already read for the most recently modified name are used; folders are not listed again — simpler — cost: a possibly old size for files that cannot be opened.
- **R59** the benchmark works only in one new folder at the root of the measured drive, for Administrators and SYSTEM only, never in %TEMP%; six measured rounds instead of five, so that read and scan go first equally often — safety, fair numbers — cost: the plan's text says five, to be corrected when the task is ticked.
- **R60** the final benchmark came after the last fixes, on the final code — cost: a later answer.
- **R61** the elevated benchmark builds and runs the checkout, so whoever runs it trusts the checkout, as with any build tool; bench.md says to run it only from a folder others cannot change — cost if wrong: on a shared PC another user who may write the checkout runs code as administrator.
- **R62** saved scans are not signed: a program of the same user can already change that user's files; but a hostile file must not panic or ask for memory out of proportion, and every later action must look at the real file again before touching it (for the actions plan) — cost: a forged scan can show wrong sizes.
- **R63** the folder walk does not hold a chain of parent handles; after opening a folder it checks volume and file id against what its parent listed and skips and counts it when they differ — simpler, no counting elsewhere — cost: in a race an elevated scan may still contact a server before refusing.
- **R64** a request stuck in the driver or on a dead share cannot be interrupted and stays documented; stop is checked between batches — cost: cancel can wait on a dead share.
- **R65** the bitmap decides whether a file record counts, whatever the gap limit — the result must not depend on the kind of disk — cost: a damaged bitmap hides records, which show up as unattributed space.
- **R66** --top lists files and folders alike in text and JSON, as --help says; unattributed is signed in both — cost: none.
- **R67** OBJ_DONT_REPARSE is taken out again — no test shows a gain, NTFS already refuses the junction, and filters that redirect AppData are legitimate — cost: relies on NTFS refusing a relative create below a folder that became a junction, which the CI test checks.
- **R68** (narrows R63) volume and file id are compared only on local volumes that support opening by id and whose root gave a usable id; no usable id means no comparison — losing a healthy subtree is worse than the race, and on a share the server decides anyway — cost: on network drives a folder swapped during the scan may be followed.
- **R69** not changed after review: (a) the unreadable count of a refresh stays a lower bound, documented — keeping identities costs a new saved format; (b) the read plan with every gap joined has at most table size / read size pieces, about 4 million for the largest table allowed, which is a bound; (c) a table with more than 262,144 records split over pieces goes to the folder scan; (d) up to 39,999 numbers kept instead of 20,000 — cost: a count that is too low after a refresh, a slow scan on one very odd kind of volume.
- **R70** a file made after the bitmap was read may be missing from a scan that is not followed by a refresh; documented, as every scan of a live disk has such a moment — cost: files of the last seconds missing until the next opening.
- **R71** (narrows R65) the bitmap decides which records the sweep of the table counts and which base records exist; an extension that an existing base names in its list and that names this base back is used whatever its bit says — a big file growing during the scan is common and must keep its size, and the sweep stays independent of the gap limit — cost: on a damaged disk an extension marked free may still count for its base.
- **R72** the budget for lists has a floor of 256 MiB, which leaves room for retries on small volumes; the size check of complete files stays on the sum of their streams — cost: up to 256 MiB read on a crafted small volume; a false size of one stream goes unreported when the sum is possible.
- **R73** parked after the third round on PR 32: (a) a base already placed from a complete older reading keeps it when a later reading during the same scan is newer — the value was true moments before and the journal names the file at the next refresh when it is told of the change; (b) failed reads of one slot named by many bases are not shared, so a disk on the edge of 512 failed reads can end the scan with one gap limit and not with the other; (c) an extension slot freed and used again by another file between two readings may count for both until the next full scan — each needs a coincidence of milliseconds or a failing disk, and each fix adds state to the most delicate code — cost: a wrong size of one file, or a folder scan on a failing disk. Minor: with_gap_limit is a starting value, not a maximum (comment).

## Left for later

Before the window is built:

- A volume scanned folder by folder from the start and unmounted between the listing and the scan
  gives an empty tree as if all were well. `check_mounted` of the scanner could answer it.
- The list of the largest entries repeats a folder and the one it consists of.
- USB drives and disks that seek were never tried on real hardware, NVMe disks were not measured.

Small, no wrong result known:

- Tree: 16 bytes per entry more for a moment while the order by id is built; a cycle of folders
  without a parent is walked again at every update; `write_names` compares the links twice; two weak
  assertions in the tests (place of the size among extra names, share of the names in `heap_bytes`).
- Folder scan: the cause of a panicked thread is dropped; one allocation for each file whose names
  disagree; `is_remote` could also ask for the device type; memory for the paths of very deep trees.
- NTFS: tens of thousands of changed files that point to the same huge list on a damaged volume cost
  memory; the reparse tag of a file whose records disagree; a compressed file with an old link tag;
  `with_gap_limit` is where the search starts, not a maximum, which its comment should say.
- Reopening: a certain need for a full scan opens the volume a second time first; the preparation is
  not stopped when the load fails quickly; `NtfsScanner::new` wants the root with its last "\".
- Saved scans: cleaning up lists the whole folder; names that differ in other flags or times within
  one file are not refused.
- Command line and texts: `ScanError::Io` always says "read error"; long or misleading names (writing
  direction) are printed as they are; skipped volumes keep the order in which they were found.
- Benchmark: a failed clean-up can leave an empty folder of its own behind.
- `volume_facts` makes two queries where one would do; no test for a panicking probe; progress
  counters wrap; no test that errors and scanners can be sent between threads.
