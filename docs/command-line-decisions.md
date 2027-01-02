# Decisions taken while building the command line

What the design and the plan left open, each with why and with what it costs. The numbers are
those in which the decisions were taken; the gaps are decisions on how the work was organised. A
decision that a later one replaced or narrowed is told as it holds now.

What the commands do and how to use them is in [the command line](command-line.md), and what `--json`
prints in [json.md](json.md). Neither is repeated here. What was decided about the actions
themselves is in [windows-actions-decisions.md](windows-actions-decisions.md).

## What matters most

- **The program shows, asks and tells.** What may be removed, and whether it is still what was
  shown, is decided by the libraries below it. It acts only through `operate`, `free` and
  `delete_for_good`, and no option switches a protection off.
- **A typed path is a name, not a proof.** What lies there is scanned, shown before anything is
  asked, and compared with that scan before it is touched.
- **In doubt nothing goes**, and what cannot be told is said to be unknown.
- **`suggest` removes nothing**, and no command carries out all suggestions.

## What a command may do

- One tree for each volume: what is nested is counted once and there is one question for all. With
  the file index of the volume the whole volume is read, else only the folder around the items.
  Cost: without administrator rights, two items far apart mean a scan of much of the disk.
- `*` and `?` are a wrong command and are never expanded.
- **B7** Where a volume or share gives no lasting ids (FAT, exFAT, many shares), what was opened is
  compared with what is listed by opening the listed name too and comparing the two handles, instead
  of refusing — else no USB stick would work — cost: none known.
- **B14** The races that need another program to exchange and restore entries within one instant are
  not closed when a path is looked up: the entry is scanned afterwards, shown, and compared by
  `operate` with the scan — cost: in such an instant the list shows another item under the typed
  path, and the person can still say no.
- **B39** (with **B37**) Nothing is removed or zipped by a name that ends in a dot or a space, also
  when written with `\\?\`: most of Windows drops the dot and finds another file. The same holds for
  what lies in a folder with such a name — cost: such things have to be removed by other means.
- **B37** `scan`, `suggest` and `duplicates` without `--delete` refuse a typed path with such a name
  unless it is written with `\\?\` — what is read must be what was typed — cost: whoever types one
  by mistake types it again.

## Questions and consent

- Only the word asked for is a yes. Deleting for good has its own question, whose answer is written
  in full.
- Questions are asked only of a console that reads whole lines and shows standard error. What was
  typed before the question is thrown away.
- `--yes` is careful: one path missing or refused, or one warning, and nothing at all is done. With
  a terminal the rest goes on after the answer.
- **B30** End of input, a paste of several lines or a line of more than 16384 characters is no
  answer; at the choice of a copy it ends the command with nothing done — cost: the person starts
  again.
- **B42** A line sent before the question that reaches the console only after the last flush counts
  as the answer: nothing can throw away what the console does not hold yet. For a person that is
  the milliseconds between key and arrival — cost: a wrong yes in that window; the move is to the
  Bin.
- **B6** Ctrl+C is held back only while work that it can stop is under way or a question waits, else
  it ends the program as usual. A command that acts holds it until its results are printed — cost:
  a press at the very end could end the program before the results are shown; the log has them.
- **B29** `zip --permanently` never offers to delete for good a folder that the Bin did not take: a
  folder is zipped to be kept — cost: `delete` has to be run for it.
- Where what was moved cannot be found in the Bin again (no lasting ids), it is not offered for
  deletion for good — cost: the person empties the Bin.

## Exit codes and JSON

- **B22** The codes are told by one table, in [the command line](command-line.md#exit-codes). All paths
  missing is 1, also without a terminal; nothing done is 1, also if all was only set aside; a
  question declined with nothing done is 4; all done although Ctrl+C came during the last item is
  0 — cost: a script reads the table and does not guess.
- A dry run ends as the real run would if all of it went well.
- **B23** A wrong command line gives 2 and its text on standard error, also with `--json`, and no
  object — cost: a program looks at the exit code first.
- In JSON one name means one thing: `size` is the size on disk, `logical` that of the content.
- **B34** Left as they are, and told in [json.md](json.md): `log` keeps coarser reasons than the
  command said, `suggest --json` has all paths whatever `--top` says, and `scan`, `suggest`,
  `duplicates` and `log` print no object when they fail — cost: a script looks at the exit code
  first.
- Every name that `--json` can give is in [json.md](json.md), and a test fails if one is missing.
- **B11** The reasons for which an operation does not begin are a closed list in the library, so
  that a new one does not compile without its words — cost: none, the crate is not published.
- **B4** A refused path keeps its own text in the library, inside the error it gives, since a window
  will need it too — cost: English texts in one more place.

## Names and paths

- A path typed in another case or by a short name is the same item: the names shown before the
  question are those of the disk. A link at the end of a path is not followed.
- A path that is not valid Unicode is written the same way everywhere.
- Every name that comes from the disk is printed without control characters.
- **B25** Names that only look alike (composed and decomposed letters, letters of other alphabets)
  are shown as they are — cost: two such files of a folder look the same in the list; the path was
  typed by the person.

## Suggestions

What is in use:

- **B19** A temporary folder with more than 500 entries, or one that cannot be asked about in time,
  is "not known": it is proposed for the person to judge, with that reason, instead of vanishing.
  Only the rule of temporary files asks — cost: such a folder may be in use; the person decides,
  Windows does not move a folder with open files in it, and the Bin gives it back.
- **B27** All the questions about use have 30 seconds together. What is late is for the person to
  judge — cost: on a very full temporary folder some entries that are safe are not told so.
- **B12** `Temp` in the local application data of the user stays a temporary folder also when `TEMP`
  says another: programs go on using it — cost: an old file that someone keeps there on purpose is
  proposed as safe.

What is left alone:

- **B13** A scanned folder that lies in a place that is closed to the rules (Windows, programs,
  application data) gets no suggestions; temporary folders are the exception — a rule cannot call a
  folder by the name of the place around it, and saying nothing is better than a wrong "safe" —
  cost: `suggest` on a folder in `AppData` says nothing.
- **B36** The shader cache of Steam under `Program Files` is not named: no exception is made to the
  protections for it — cost: some gigabytes that a player frees from Steam.
- **B41** A folder that merely holds something with a name that ends in a dot or a space can be
  named: it goes to the Bin as a whole, opened by its own name. Its zip is expected to be refused by
  the check of the zip (not tested) — cost: a proposal that is refused.
- **B21** A folder made by hand as `$Recycle.Bin\<SID>` counts as a Bin, and a lasting refusal of a
  zip behind 100 refusals for the cloud gives no answer — cost: a wrong or a missing suggestion,
  never a deletion.

What Git tracks is read from the index of the repository; `git` is never started, since a
repository can hold settings that make it run commands.

- **B10** Every repository on the way up is asked, not only the nearest — cost: a little more
  reading.
- **B16** A repository without an index file is "not known" — cost: no suggestion for the folders of
  a repository that was made and never used.
- **B8** A bare repository inside a folder that can be built again is not recognised — very rare,
  and the folder goes to the Bin — cost: such a folder can be called safe.
- **B9** A setting of the repository that goes on over several lines is not put together: the hash
  of the repository is then "not known" and the rule says nothing — cost: a suggestion missing.
- **B17** `GIT_INDEX_FILE` is not looked at: it is a setting of another process — cost: files staged
  only in such an index are not seen.

## Duplicates

- **B18** A folder that is refused is told so only after its scan, since the protected places need
  the tree — cost: some seconds of waiting before a "no".
- A person chooses each copy that stays, and `--yes` is refused.
- **B31** A file overwritten with as many other bytes and its old write date, between its check and
  its move, is not told apart — cost: it goes to the Bin, and with `--permanently` it is gone.
- **B32** If the chosen copy changed and the other file has two names, one name of it may still go:
  the other name keeps the content — cost: one name of a file, no content.
- **B33** A skipped group whose members all go with chosen folders is not told as lost, as each
  content stays in the folder that is kept — cost: none in content; the person is not told.
- One file at a time is read, four on a local solid-state disk.

## Zip

- A zip is made beside its folder, never over another file, and checked before the folder moves.
- Nothing is zipped on a disk that keeps no time of the last change (FAT, exFAT) or on a network
  one, since a change during the zip could not be told. The reasons are in [json.md](json.md).
- **B28** Files exchanged during the zip and put back before the move are not looked for: the
  original then lies in the Bin, and `free` refuses what the archive does not hold — cost: a zip
  with other content than the folder, the folder in the Bin until the person empties it.
- **B26** A hard link made between the scan and the answer is not looked for, and freed amounts are
  told as "about" — cost: in that case an amount is told as freed that is not.

## Speed

- **B20** As administrator, `delete` reads the file index of the whole volume also for one small
  file — the index knows every name of a file — cost: measured on one large system drive, 10 to 25
  seconds the first time with a busy disk, about 1 second with the saved scan.
- **B40** `suggest` asks the guard of the actions about every entry, which added 2.0 to 2.8 seconds
  to runs of 39 to 61 seconds on a whole system drive — one judge for proposing and acting cannot
  drift apart — cost: that time on each run.

## Tests

- The sequence of `delete`, `zip` and `duplicates --delete` is tested with a stand-in for Windows,
  so every way through it runs without a Recycle Bin. The real Bin is used only on the virtual disks
  of CI.
- **B5** One test goes through `\\localhost\C$`: it does not leave the computer, and skips where the
  share is closed.
- A test that types ahead does so before the program starts, so that the order is certain.
- **B1** The program has its own `Terminal` and words; `xtask` keeps its trial command and its
  copy — a tool for developers is not worth a shared library — cost: two copies.

## Known limits

Besides those above (B14, B26, B28, B31, B32, B33, B41, B42):

- **B43** `scan`, `suggest` and `duplicates` look up the volume before they refuse a name that ends
  in a dot: slow on a share that is off.
- **B43** `duplicates <x.\*> --delete` ends with 1, not 2, and `duplicates \\?\...\old. --delete`
  searches before it shows that no copy can go.
- **B43** `--yes --dry-run --json` with something missing or refused has `stopped` null, where the
  real run has `not_confirmed`.
- **B43** The reason of a synced project says that it may be in use or has no pinned versions,
  though it is to be judged only for being synced.
- **B43** `scan \\.\C:\dir\old.` scans `C:\dir\old`.
- The command line has no option to ignore a suggestion, no changeable thresholds and no duplicates
  across disks; `programs` and `compress` come with those parts.

## Left for later

- **B43** One wording for a check of a zip cut short by Ctrl+C is never reached with a real disk.
- **B20** Walk the folders first and read the index only if a file has other names.
- **B40** Make the guard cheaper for `suggest`.
- Remove the trial command of `xtask`, which `gigasift delete` replaces, and with it the second copy
  of `Terminal` (B1).

## Tried by hand

On 2026-12-30, on Windows 10 Pro 22H2 (19045), a person tried a release build of the command line
as merged, on made-up files on a local NTFS system drive:

- `delete` of a file and a folder: both went to the Recycle Bin, and the file was then restored from
  there;
- `zip` of a folder of 34 MiB: the zip was written beside it and the folder went to the Bin;
- `duplicates --delete` with two groups: the chosen copies stayed and the other two went to the Bin;
- `delete --permanently` of a file: it went to the Bin and was then deleted for good;
- `log` listed all of this.

All was found as it should be.

Not tried by hand:

- the trial commands of `xtask`, `try-actions` and `look-at`;
- a run that is known to be as administrator, or known to be without those rights: it was not
  recorded;
- a network drive;
- deleting for good what the Recycle Bin does not take.
