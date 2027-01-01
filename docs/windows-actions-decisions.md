# Decisions taken while building the actions on Windows

What the design and the plan left open, each with why and with what it costs if it was wrong. The
numbers are those in which the decisions were taken; the gaps are decisions on how the work was
organised. A decision that a later one replaced or narrowed is told in the entry of the one that
holds. How the Recycle Bin behaves, and how an item is moved into it, is in
[recycle-bin.md](recycle-bin.md).

## What matters most

- **The tree decides what the user is told, the disk decides what is done.** Warnings and lost
  copies are worked out from the scan; before anything moves or goes, the item is opened, held and
  checked again, and a copy that must stay is looked for on the disk (A118).
- A program acts only through `operate`, `free` and `delete_for_good` (A93, A131).
- **Never touched:** what is protected (Windows but for some temporary and crash-dump files,
  installed programs, other profiles, the program's own data and file, system folders; of the
  folders around these and of the user only the folder itself), what holds a protected place, the
  root of the scan, a folder listed twice, an entry without a place, and the target of a link.
- **Never moved to the Bin:** what is only in the cloud and what another program has open for
  writing. A file added to a folder during its listing goes with the folder (A12).
- **Never deleted for good:** a folder in the cloud, a file that a program has open (but see A49),
  and what was not shown for approval. A file only in the cloud can be, after the second review has
  warned of it.
- **Last copies:** while the tree has another member as the search saw it, a plan of the members of
  a group alone never takes all of them; a last copy that goes is told first (A66, A132).
- **What lies in a Bin is no copy**, whether it is Windows' own or that of a NAS (A142, A143).
- **Looked at again before `free`:** the entry in the Bin is the one that was moved, and the archive
  or the copy that stands for it is still there, unchanged and held (A64, A121). Else it stays in
  the Bin.

## The decisions

### Scanned items, places and their protection

- **A5** data of the program that exist on the disk but not in the tree are listed as missing, not an
  error — the folder is made by the first save, right after the first scan, and every action would
  be refused — cost: none known.
- **A6** of the program itself only the executable file is protected, not its folder — people start
  it from Downloads or the desktop, and the whole folder would be refused — cost: files somebody puts
  beside the program are not protected.
- **A7** a single file of the Windows folder that a rule can propose (such as MEMORY.DMP) can be
  freed; of folders such as Temp only the content — the design excepts what the rules propose —
  cost: none.
- **A8** protection depends on where things really lie on the volume, not on how a root or a place is
  spelled nor on which folder was scanned; an exception is never reached through a link; what cannot
  be looked at is an error unless a protection certainly in force refuses all of it — one rule
  instead of many special ones — cost: on some scans no action is possible until the obstacle is
  gone.
- **A9** ProgramData, the AppData folders and Program Files (x86) without a path are an error;
  Desktop, Documents, Downloads, Pictures, Music and Videos fall back to their usual name in the
  profile; only the OneDrive folder and the 64-bit Program Files may be absent — cost: no action on a
  PC whose Windows lacks one of the first group.
- **A10** tests that make a drive letter, even with `subst`, run only in CI — they change the session
  of whoever runs them — cost: that case is not seen locally.
- **A13** a network root is one the user chose to scan, so opening it may ask its server; a local
  path never leads to a server through a link — cost: none.
- **A15, A20** a place whose way cannot be read to the end may lie on any volume, so it is an error
  for every scan, whatever covers the point where the way was lost. Excepted: a profile lost inside
  the Windows folder under a protection certainly in force, as those of Windows' own services, which
  a standard user cannot list — cost: a person's profile registered there and leading elsewhere
  through a closed link would go unnoticed.
- **A16, A23** if the Windows folder is reached through a link there are no exceptions inside it;
  otherwise Windows\Temp may be cleaned however it was reached — cost: no cleaning of it on a PC
  with such a link.
- **A17, A30** a program that swaps a checked folder for a link to a server in the instant between
  check and use is outside what is protected from — nothing is lost, and Windows itself would ask
  that server — cost: a request to a server in that race.
- **A21** a volume locked by BitLocker or not ready counts as absent; a local folder registered as
  `\\localhost\...` is told as missing — nothing on it can be scanned, and places are read for each
  operation — cost: that spelling, which Windows does not write, is not protected.
- **A22** the names Windows keeps at the root of a volume are looked up on the volumes on the way to
  the scanned folder and on the one of Windows, not on every volume — a folder linked from the root
  of a third disk is an ordinary folder where it lies — cost: its content can be chosen; it goes to
  the Bin.
- **A24** a registered program counts only where the registered path is inside Program Files; one
  outside that cannot be followed is ignored — the entry is a courtesy of the installer and often
  wrong — cost: a program linked into Program Files through a closed folder can be chosen; it goes
  to the Bin.
- **A26, A33** for profiles and synced folders the type of the registry value decides: REG_SZ is
  taken as written, REG_EXPAND_SZ is expanded, and an unset variable is an error. A value that is its
  own name (`TEAM=%TEAM%`) counts as unset — such a value names no place — cost: actions refused on
  such a PC.
- **A138** a scan of a share asks the servers of all registered places; a scan of a local disk asks
  none — leaving servers out to save waiting could lose a protected place — cost: a share scan waits
  for a server that is off.

### Opening an item and knowing it again

- **A11, A124, A115** where a volume gives no lasting id (exFAT, and ReFS where an id does not fit
  64 bits), an item is known by path, kind, size and date to the second. The duplicate search tells a
  file with a lasting id by size, date and id, and a folder by one sum over the names, structure and
  files of all it holds, with its path if one of these files has no lasting id. The ids of folders
  are left out, as a scan may make them up — only a replacement made on purpose has all of them
  equal — cost: such a replacement goes to the Bin, or for good after the second confirmation; on
  FAT and exFAT a renamed or moved copy does not count until a new search.
- **A12** a file added to a folder already listed, while the listing goes on, goes to the Bin with
  the folder, and `delete` never removes what was not approved — it is the same case as one added
  right after the listing — cost: the user finds that file in the Bin.
- **A14** a file with another name outside the scanned folder and an outdated listed size is refused
  as changed — the safe side — cost: a refusal that a new scan cures.
- **A18** where a reopened handle is not surely the same object (network drives), it is compared by
  id, kind and creation time; without an id there is no action — cost: no action on network drives
  that give no ids; they have no Bin either.
- **A19** a folder whose content cannot be listed without the cloud is refused, whatever the scan
  method; the cloud state of an item opened directly comes from the listing of its held parent —
  never cause a download, never a silently incomplete listing — cost: folders partly in the cloud
  are never moved.
- **A28** a folder renamed only in letter case after its entries were listed is still that folder,
  checked by id — what is acted on is the held item — cost: none.
- **A29** an item that a cloud program takes offline between opening and asking may be seen as here;
  the state is read again before every move — a window of milliseconds — cost: a file kept only in
  the cloud put in the Bin, from where it is restored.
- **A34** the test hooks can be built into a release only with all features and debug assertions
  switched on by hand — whoever does that builds a debug library on purpose — cost: none for users.

### Duplicates and archives: what is read

- **A35** files compressed for programs (WOF) and deduplicated files are read through their filter,
  so with their real content, and so is a file synced with a cloud that is wholly here; any other
  reparse point that is not a link is refused as a duplicate — cost: files of rare storage systems
  are never called duplicates.
- **A36** a file that somebody has open for writing is in use; duplicates are compared byte by byte
  right before the move, and again before a deletion for good (A108) — a program that wrote through
  a mapping after closing the file is told by nobody — cost: the copy that goes can be newer than
  the one that stays.
- **A37, A39, A68** nothing is zipped where the volume keeps no time of the last change (FAT, exFAT)
  or is a network one, as minutes pass between reading and check; duplicates are allowed, being read
  again right before the move. Where there is no such time, `free` keeps in the Bin what a copy or
  an archive stands for — cost: no zip on such volumes, no "free now" for duplicates on fixed exFAT
  disks.
- **A40** a stamp of a duplicate keeps whatever change time the disk answers, also on FAT and shares
  — one more value to compare can only refuse more — cost: none.
- **A43, A44** a duplicate is opened with the reparse state it was chosen on, and every stamp refuses
  one that no longer has it. A program that puts back write date and change time defeats any stamp —
  it could delete the file itself with those rights — cost: none by accident.

### The Recycle Bin and the move

- **A3** what GitHub's Windows images show about the Bin holds for Windows 10 only as an assumption;
  whatever cannot be read or recognised is refused — cost: on some PCs items are set aside without
  need.
- **A25** an item goes to the Bin by a rename of the opened handle into the user's folder of the Bin,
  with a card of our own; `IFileOperation` is not used — it deletes for good a file over the capacity
  while reporting success — cost: an undocumented format; whatever is not recognised is refused.
- **A31, A38** nothing is moved unless the recipe's conditions hold: a card made new under a free
  name, both folders of the Bin real and held before the Shell is called, nothing only in the cloud,
  a capacity above 0, the user of the process owning the session, every card with content of version
  1 or 2 — cost: more refusals, none on an ordinary PC.
- **A32, A59** the card names the real place, taken from the handle, through the letter or folder
  where the volume is mounted; a volume mounted nowhere is refused. A letter or mount folder that
  changes afterwards leaves the old place in the card — cost: Windows restores to a place that is no
  longer there; the item is in the right Bin.
- **A41, A42, A46** order: local disk and user; hold the item; real place, holding every folder up to
  the root and asking again until it stays; Bin on; both folders real; access list; cloud and room in
  one pass right before the card; card; move. A folder is walked from its handle, never by its path —
  what is inside a folder cannot be held, so it is counted last — cost: a folder that grows by more
  than the margin in that instant goes over the capacity.
- **A47** settings of the Bin or its access list changed between their check and the move cannot be
  held — cost: only if an administrator or a policy changes them in that instant.
- **A56, A58** once the real place is known, nothing goes by a path with a letter: the card is made
  relative to the held folder of the Bin and the move names its target relative to it. The folders
  of the Bin are held sharing reading and writing: sharing only reading stops our own move and stops
  no junction, while the open card does — cost: none known.
- **A60** "too large" is what would not fit even in an empty Bin; shares and removable drives are
  "not supported" — "full" would make people empty the Bin for nothing — cost: none.
- **A75, A101, A80** the call that makes the Bin of a volume can answer success with the folder of
  the user missing; it is asked again after 100 ms, 300 ms and 1 s, and no folder of the Bin is ever
  made by us. It was seen with volumes mounted a moment before, where a refusal that changes nothing
  is accepted — cost: under two seconds, on a disk without a Bin.
- **A76** after a move that answered with an error, the item is asked where it is: if it is in the
  Bin under our name, its card stays and the answer is success — cost: none seen.
- **A82** where the volume gives no lasting id, an item goes to the Bin with no receipt, so "free
  now" is not offered for it — cost: the user empties the Bin by hand.
- **A83, A90** what cards say is remembered, a card being read through a handle that keeps writers
  out; one rewritten through a handle that stays open counts with its old size until it closes —
  only this user, administrators and SYSTEM can write there, and reading all again costs about
  190 ms per item with 10,000 cards — cost: the Bin may go over its capacity in that case.
- **A84, A92, A98** one lock for the whole process from before the folders of the Bin are looked at
  to the end of the move; between processes the lock of the log does it — two items that each fit
  would take the same room — cost: a disk that hangs, or a Shell that does not answer (60 s), stops
  the moves on the other volumes meanwhile.
- **A85** a thread that acts for another user is refused before anything else — one token answers for
  session, settings and place — cost: none.
- **A86** all users share the Bin of exFAT and each has a capacity nobody else can read; written as a
  limit — Explorer does the same — cost: another user's next deletion may drop older entries.
- **A87** a panic between card and move blanks and removes the card; the process ending in that
  moment leaves it — cost: a card that stays.
- **A88, A100** the call that makes the Bin gets 60 s; then the answer is "unknown" and that platform
  does not ask that volume again. "Unknown" comes before "too large"; a folder that Windows refuses to
  move is told as in use, a file as denied — a stuck call cannot be ended — cost: 60 s once per scan.
- **A91** the call left behind may later make an empty Bin folder, also through a junction put there
  meanwhile — it makes only empty folders, and only where the user or an administrator put the
  junction — cost: an empty folder in a strange place.
- **A97** where the program's data folder is on a disk without owners (exFAT, FAT32) no log opens,
  so nothing is moved — cost: such a PC can only look.
- **A99** a move refused because the name is taken moved nothing: the card is taken back without
  asking. After other errors, if the item does not tell its place, the card stays, as it may be all
  that names the moved item — cost: a card beside nothing.

### Deleting for good

- **A48, A53** without a journal entry to compare, an item written within the step of its disk's
  dates (4 s on FAT, 100 ms elsewhere) is refused as just changed. On FAT and exFAT a rewrite of the
  same size with the date put back cannot be told; refusing everything would leave USB sticks
  without deletion — cost: a fresh file is deleted a moment later; that one rewrite is lost. On
  network volumes the clock is another one.
- **A49** a program that has another stream of a file open and shares deletion is not looked for —
  it has agreed that the file may go — cost: it loses what it writes there.
- **A50** what is left is a minimum where something cannot be listed, and the answer is never
  "whole" — nobody can count it — cost: none.
- **A51** a link is looked at again after it was approved, target and tag included — only the link
  ever goes — cost: none.
- **A52, A55** a deletion mark is taken back after every attempt, also one that answered an error,
  and the folder tells what happened. If Windows refuses both to restore read-only and to take the
  mark back, the answer does not name the lost attribute — two failures in a row on disks without
  the flags — cost: such a file stays writable.
- **A54** the change journal that a test makes on its virtual disk stays — the disk is thrown away —
  cost: none.

### Operations, the log and what `free` checks

- **A62, A67** `operate` returns one value that holds the outcome and what stands for each item moved
  (the archive as made, or the copy that stayed as verified), and `free` takes that value — the two
  cannot be mixed with those of another operation — cost: "free now" can refuse after the user
  touched the archive.
- **A63** the path of a new archive is told by that value — not only by what has to be read again —
  cost: none.
- **A64, A65** what stands for an original is held open, sharing only reading, from its check until
  the move or deletion has ended; what is in the Bin must be what was archived — a file can appear in
  a folder after its last listing — cost: none is lost; the space is not freed.
- **A66, A119** a folder chosen by itself goes whole, with the last copies in it, and the program is
  told which groups lose all copies. Groups found after `operate` are not known to its second review:
  such items are chosen anew — cost: the warning has to be shown.
- **A69, A74** the log never writes into a file it did not make: its temporary file is made new, and
  in the held private folder a log that is a link, not a plain file or has more than one name is
  refused. Nothing is guessed from the content — a swap needs somebody who can write in the program's
  folder — cost: lines added to a file that the user put there on purpose.
- **A70, A81** the public functions take no path for the log: it is always in the program's own
  folder, in a folder of its own, so that the folder above may be a link or a volume root — cost:
  none.
- **A71** the log does not name an archive whose original stayed, and it exceeds its limit when it
  cannot be compacted — the intent names the folder, beside which the archive is; an operation is not
  refused for that — cost: a log above 8 MiB.
- **A77, A78** what stands for an item is opened as items are: every folder above held, link and
  cloud state asked of the opened handle. An archive is known by the identity of the file that was
  written, taken while it was open for writing — cost: whoever swaps names at exact moments with the
  user's rights could delete the files anyway.
- **A93, A131** the platform type and its trait implementation stay public, with the documents saying
  that a program uses only `operate`, `free` and `delete_for_good` — the trait belongs to another
  crate, tests need it, and such code can call Windows directly — cost: the compiler does not stop a
  mistake in our own interface.
- **A94, A139** `operate` and `delete_for_good` read the protected places anew at the start and once
  more after the preparation, and do nothing at all if an item is no longer allowed or has a warning
  that was not shown; the groups given to `operate` must be those shown at the review. Places are not
  read for each item — it would cost time on every operation and some instant would stay — cost: a
  folder that becomes synced while an operation runs is not noticed.
- **A95, A105** `delete_for_good` is public, with log, places and copy checks, for what the Bin does
  not take, and returns a plain outcome — otherwise every program would build it — cost: none known.
- **A96** `Journal::open_exact` takes a path as given, for a caller that resolved and holds the
  folder, and a reviewed final plan gives its tree — cost: two more public functions.
- **A102, A103** every tree gets a number when built or loaded, kept by updates and clones, not saved;
  `operate` refuses another tree, and `delete_for_good` takes only a review made for the tree of its
  platform. `free` does not ask: the scan is refreshed after every operation, and `free` is guarded
  by volume, folder and receipts — cost: a new scan needs a new platform.
- **A108, A112** for a duplicate file, what was seen through the handle that read it must be what the
  deleting handle sees. Where the volume tells no change (FAT, exFAT), and inside a duplicate folder,
  the check of the scan stands — cost: a write that hides itself there.
- **A109** the examples ask and stop without a clear yes — they are what gets copied — cost: none.
- **A110** while a folder stays and is held it can still get new entries, and the last flush of the
  log can fail after the intent is on the disk — Windows does not stop the first; the second is told
  by the log's `finish` — cost: an ending missing from the log.
- **A111, A113, A114** the second review is made by the value of the operation itself, which notes
  path and identity of the members of the groups it touched and finds them by those, never by their
  number in the tree. A member counts as taken by path alone, and as staying only if found as noted
  and untouched by the plan — a wrong "first operation" cannot then be written — cost: members
  renamed since count as gone, a warning too many.
- **A118** before an item is touched, for every group it takes from and that was not told as lost,
  one copy that stays must be found on the disk as noted, else the item stays. This replaces counting
  updates of the tree and records of earlier operations and reviews (**A107, A116, A117**): stale
  trees, several reviews, older scans and other hands are closed at once — cost: one look at the disk
  per group.
- **A121** `operate` notes the copy it looked at, and `free` looks at it again right before the item,
  or at the archive if the copy went into one; what was told as lost needs no check. The duplicate
  search keeps a short sum of each member as it saw it, and a member that the tree has otherwise is
  no copy — groups can be older than the tree — cost: `free` may refuse although a third copy exists.
- **A122** a copy that is not read is not held: between the look and the move another program can
  change it, and a rewrite that keeps size, date and id is not seen — cost: a window of moments.
- **A123** an archive stands for a copy only if the folder ended in the Bin and the archive holds that
  very copy — cost: `free` keeps an item where the archive might have done.
- **A125** the trial command makes each file and folder itself, notes their ids and goes on only if
  the scan holds exactly those — it acts on the real Bin — cost: a program of the same user working
  against it at that moment could get a file of its choice into the Bin, to be restored.
- **A126, A127** an item inside a member folder is compared with the same relative place of the copy,
  if the member was as seen. If the member changed, every file of the copy with the size of a file in
  the item must be there, above 100 of them the whole copy — listing the whole copy each time took
  67 minutes for 10,000 items — cost: about an hour, cancellable, in such an extreme case.
- **A128** `look-at` refuses a link it cannot read — asking for its volume might contact a server —
  cost: none.
- **A129** files that an item needs may be found in different copies, as every content that goes
  stays somewhere; a copy with a cloud-only file does not count; a copy folder held open by another
  program is told as in use — cost: the files of one folder may survive in two places, or a warning
  too many.
- **A130** the memory of the needs of items in a changed member is bounded per item and group (100
  references), not as a whole: about 390 MiB, briefly 600, for 100,000 folders of 100 files chosen
  one by one — cost: that memory in that case.
- **A132, A135** the refusal that keeps one copy holds only while the tree has another one as seen.
  A member whose group has none is told as lost and goes once confirmed, chosen itself or inside a
  folder. Other names of member files count as the member where ids last; names of files inside
  member folders are not followed — the search suggests no copy that is not there — cost: such a
  file can go untold if both folders of its group were deleted since the search.
- **A133** a group that lies inside the kept copy of another takes one operation per level, the outer
  group first — the documents say so — cost: a refusal if a program puts both in one plan.
- **A134** a second archive of a folder gets no other name: the old one goes first, and both can be
  in one plan — cost: a step more; a name in the choice is for the command line.
- **A136** (with A72) the archive is renamed and removed through its own handle, and the ids of the
  files as they were read are part of what `free` compares. On macOS and Linux, by path, the trait
  asks to look before and after — cost: see the limits for Unix and ReFS.
- **A137** a member that loses one name of a file stays a member under another one. Places are read
  again right before the first item. A second synced folder inside an item already shown as holding
  one does not stop the operation — the user was told that the deletion reaches the cloud — cost: it
  reaches one more folder than the text named.
- **A140** an index scan flags as cloud every folder synced through the cloud files of Windows
  (OneDrive and the like): warning, no zip, no duplicate as a whole. A folder marked offline by hand
  is not deleted for good — what such a folder lacks cannot be told from the index — cost: who scans
  as administrator cannot zip a synced folder.
- **A142** what lies in a Bin is never a copy that stays, neither another name of a file nor a member,
  in any folder with that name — it goes when the Bin is emptied — cost: a warning too many for
  whoever keeps files there on purpose.
- **A143** on a share, `#recycle`, `@Recycle`, `.recycle` and `trashbox` count as Bins; `Recycle Bin`
  is left out as ordinary words — cost: a warning too many for a plain folder `trashbox`.
- **A144** a folder inside a recycle folder that a server exports under another name cannot be told
  from this PC — cost: a copy in there counts as one that stays.

## Limits, as one meets them

Volumes and file systems:

- Without lasting ids (exFAT, FAT, ReFS with ids wider than 64 bits, some servers) a replacement
  with the same path, kind, size and second is not told apart (A124). The archive check has no id to
  compare on such ReFS files, so a file exchanged twice while the archive is made is not told (A136).
- FAT and exFAT have no time of the last change: no zip, no "free now" for what a copy stands for,
  and a rewrite with the same size and date is deleted (A53). exFAT gives no "free now" at all
  (A82). FAT32 has no Bin that the program uses.
- Network volumes have no Bin and no zip, and their clock can differ from that of the PC. A
  case-sensitive folder on a share is refused with Windows' own error.
- On a Samba server a folder may go although an error was answered; this was seen from the outside
  only.
- On a PC whose program data are on a disk without owners nothing is moved (A97).

Cloud:

- A folder that becomes synced while an operation runs goes unnoticed (A139); a second synced folder
  in an item already told is not named (A137).
- After an index scan all synced folders count as cloud (A140). A downloaded file that stays marked
  sparse under a cloud tag stays flagged.
- A scan of a share waits for servers of registered places that are off (A138).

Copies and space:

- Recycle folders shared under another name are taken for ordinary folders (A144), and on a PC's own
  disks a folder with the name of Windows' Bin counts as one, whatever it is.
- Names of files inside duplicate folders are not followed (A135).
- If one name of a file is in the Bin, the folder with the other name cannot be zipped until the Bin
  is emptied: it is refused for having several names.
- A file that lost one of its two names counts as freeing nothing until the next search.
- A copy that is not read can be changed between the look and the move (A122).
- An item deleted only in part counts with all its space as still in the Bin.
- A hard link made after the search is counted only while the name that the search noted is there;
  else it can give a warning too many.

The Recycle Bin and the log:

- What [recycle-bin.md](recycle-bin.md) lists under "What can still happen" (A47, A59, A84, A86,
  A90, A91).
- Between processes only the log keeps two operations apart: code that calls the platform directly
  has no such guard (A93).
- The log can exceed its size and does not name an archive whose original stayed (A71).
- One file of several names whose read-only attribute cannot be restored stays writable (A52).

macOS and Linux, where only the shared libraries exist and no implementation of the archive platform
is in the repository:

- The archive is renamed and removed by path, with a look before and after: a file put there between
  the look and the call has the other name for that moment when renaming, and is lost when removing
  (A136).

## Not tested

- Real cloud files, of any provider. The tests set tags and attributes by hand.
- A true standard user (only the administrator without the rights was), and elevation with another
  account.
- Loss of power, also during a move or a shortening of the log.
- Servers that are not Windows, real network disks and mapped drives, recycle folders of real NAS
  devices.
- Real FAT and exFAT media for ids taken over by another file: only virtual disks.
- Encrypted and removable volumes; Storage Sense and Disk Cleanup; macOS with the archive platform.
- Windows 10, and Windows 11 on x64, in CI.

Tried by hand, on 2026-12-30: the actions were used through the command line, a release build on
Windows 10 Pro 22H2 (19045) and made-up files on a local NTFS system drive.

- A file and a folder were moved to the Recycle Bin, and the file was restored from there.
- A folder of 34 MiB was zipped, and it went to the Bin.
- Of two groups of duplicates the chosen copies stayed and the other two files went to the Bin.
- A file was moved to the Bin and then deleted for good.
- The log listed all of this, and all was found as it should be.

The trial with `cargo xtask try-actions` was not made. For moving and for freeing it is not needed
any more: `gigasift delete` and `zip` use the same `operate` and `free`.

What stays untried by hand: a run that is known to be as administrator, or known to be without
those rights, as it was not recorded; a network drive, for which `look-at` was not run either; and
`delete_for_good`, for what the Bin does not take.

## Left for later

Behaviour:

- Two safe dead ends with cloud-only copies, and a member whose only other copy is in a folder zipped
  by the same plan, which is refused although nothing is told as lost.
- A failed question about how a file is compressed is told as "compression has changed".
- After two refusals in a row an item is told as deleted in part, not with the error about read-only.
- If another program opens the new archive without sharing its deletion, in the instant after it is
  closed, the work is lost and an unfinished file is left and told; there is no second try.
- The archive being written shares deletion, so another program can rename or mark it meanwhile; it
  is then refused.
- A log whose name differs in letter case is refused.
- A registered install path that cannot be understood at all (a device path, a path without a drive)
  is dropped.
- OneDrive folders after an index scan could be asked live when chosen; a name for a second archive
  belongs to the choice. Both are for the plan of the command line or the window.

Cost and tidiness:

- A cap for the memory of A130.
- Two ways of resolving a path (the folder of the saved scans and the protected places); questions
  asked twice about an item and about a mounted volume; repeated lookups and copies; quadratic work
  on the path of a very deep item; one failing call per folder on exFAT; more system calls than
  needed for the id of each archived file.

Tests:

- No test holds: that the size of a file with several names is looked up once, or that ways up are
  remembered when the copies are noted for an operation; that the three operations force the end of
  the log; that the second reading of the places comes after the preparation and not only after the
  log is opened; the scan of a share or a mounted volume with a Bin in it; the real index scan with
  the real Bin; freeing only one of two folders that share a file first.
- With a volume mounted in a folder, one test refused once on exFAT for a cause not proven (it now
  tells the paths) and was once denied its own rename on ARM (it now waits, and no run has shown
  that wait at work). Another, which asks the place twice, failed once on exFAT.
- Three tests of the journal count on each having its own thread. The disk tests of `operate` share
  one log and need a process each.
- One test of encrypted files runs wherever `GITHUB_ACTIONS` is set although it makes a key for the
  user; the tests that close a folder need `USERNAME`.

What a program misses or finds awkward:

- A `WinPlatform` can only be made from a scanned tree, so there is no check of a route without one.
- `Status` and `Stop` cannot be cloned: results kept apart from the value that `free` consumes are
  copied by hand.
- `NoBin`, `Failure`, `Skip` and `Status` have no text of their own.
- `left_without_copy` gives places in the list of groups; the program words the warning.
- The choice of a zip wants an estimate that the program makes with the survey of the archive.
- The folders left out of the duplicate search take no account of a folder that the user chose inside
  application data.
- Nothing public tells the version of Windows, the identity behind an open handle, or compares an
  archive with what was zipped.
- The refusal of a volume mounted in a folder can be told from others only by its text.

## A read-only check for a person with OneDrive

In Windows PowerShell, pick a file "always keep on this device", one "available on this device", one
online-only and a folder that was never opened. For each:

```powershell
'{0:X}' -f [int](Get-Item -LiteralPath 'FULL PATH' -Force).Attributes
```

Expected: the first two without 200 (sparse), 1000 (offline), 40000 and 400000 (recall); the
online-only one with 400000, or 1000, or both, and 200. For a file that was fetched just by opening
it, this also tells whether it stayed sparse:

```powershell
fsutil sparse queryflag "FULL PATH"
```

Then, in an administrator prompt, what the index keeps (also read-only):

```powershell
fsutil file layout "FULL PATH"
```

Look at the attributes of the online-only file (sparse or offline expected) and of the never-opened
folder: if the folder shows "recall on data access" there, the index scan can stop flagging the other
cloud folders.
