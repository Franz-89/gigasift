# Benchmarks

## How to run

From an administrator terminal, in the repository:

```sh
cargo xtask bench C:
```

`C:` is the root of the local NTFS drive to measure. The command builds the release of
`gigasift` and runs it as a new process for every measure. It does one round that is reported
apart and then six measured ones; `--rounds N` changes the six, and an even number keeps the two
orders balanced. Progress goes to standard error, the results to standard output as Markdown
tables, with no names of files or folders.

Without administrator rights it stops with exit code 2.

For numbers worth keeping, close other programs and do not use the PC while it runs.

`cargo xtask try-actions <new folder>` tries the actions on the real Recycle Bin, on files that it
makes there; `cargo xtask look-at <folder>` says, changing nothing, whether a folder is accepted.

The command builds and runs the code of the checkout as administrator: run it only from a folder
that other users of the PC cannot change.

### What it writes

- Everything goes in one new folder, `gigasift-bench-*`, at the root of the measured drive, never
  in the temporary folder or in `%LOCALAPPDATA%\Gigasift`: the saved scans and the 10,000 small
  files.
- From the moment it exists only administrators and SYSTEM can change that folder; a drive whose
  root lets others delete what is in it would let them move it, so nothing is deleted in it
  unless it is held and was found to be the one made. The saved
  scans hold the names of the files; as with the program's own, the folder that holds them is
  also open to the user who runs the benchmark.
- It is removed at the end, also after an error or Ctrl+C.
- A run that is killed leaves the folder behind. The next run **on the same drive** removes it,
  if it finds it exactly as a run leaves it; otherwise it says so and leaves it alone.
- Before every measure the drive is flushed and left alone for 2 seconds.

## Rounds

Every round runs one measure of each kind, so that a busy moment does not fall on one kind
alone:

1. the read of the file table and a full scan, each going first in half of the rounds;
2. a reopening of the scan just saved, with nothing changed by the benchmark;
3. 10,000 files are created and then deleted;
4. a second reopening, which has them in the change journal.

Median, minimum and maximum are those of the measured rounds. The first round is apart because
the program itself is not yet in the file cache; the volume is always read without the cache.

## What the numbers mean

| Measure | Meaning |
|---|---|
| Read of the file table, time | `gigasift bench-read`: opening the volume and reading its file table with the plan of a scan (same handle, reads at a time and gap limit), making nothing of the data. The few records that a scan reads a second time are left out |
| scan | Full scan, from the start until the tree is ready in memory; saving is not in it |
| save | Writing the saved scan |
| load | Reading the saved scan and, on a disk that does not seek, getting the volume ready for the refresh at the same time |
| refresh | Applying the change journal to the loaded tree |
| until ready | From the start of a reopening until the tree is up to date: what the user waits for |
| whole process | From starting the program to its end, printing and saving included |
| peak memory | Largest working set of the process |
| Entries | Files and folders in the tree of a full scan |
| File table read | Bytes read by `bench-read` |
| Saved scan | Size of the saved file |
| Tree bytes per entry | Memory the tree holds, names included, divided by the entries |
| Unattributed share | Space Windows counts as used that no entry accounts for, over the used space. Below zero the tree counts more than is used, which misses the goal |

The goals are checked on the medians: full scan 10 s or less and at most 1.2 times the read
alone, reopening 1 s or less, 120 bytes per entry or less (with names of 24 bytes on average),
unattributed space 1% or less.

## Results

Medians of six rounds on a quiet PC. Goals missed are in the last column.

| Date | Commit | Machine | Read (s) | Full scan (s) | Reopen (s) | Reopen after 10,000 files (s) | Peak memory (MiB) | Bytes per entry | Unattributed | Goals missed |
|---|---|---|---|---|---|---|---|---|---|---|
| 2026-12-27, 14:00 | 0a39b41 | A | 9.71 | 10.80 | 0.79 | 0.83 | 404 | 107.4 | 0.83% | Full scan |
| 2026-12-27, 19:00 | 91e0bcf | A | 8.98 | 9.37 | 1.14 | 1.22 | 405 | 107.1 | 0.76% | Both reopenings |
| 2026-12-27, 20:45 | f9eedc3 | A | 8.33 | 9.85 | 0.51 | 0.54 | 404 | 107.0 | 0.74% | None |

Machine A: AMD Ryzen 5 3600, 32 GiB, SATA SSD of 1 TB, Windows 10; system volume with 2.4 to 2.6
million entries and about 2,700 MiB of file table to read.

The full scan goes from 9.21 to 11.80 s in the six rounds of the last run: the disk sets the pace,
and the limit of 10 s is met with little to spare on this volume.

Between the first two runs the reopening became slower without a change in the code: in turns, the
build before the last fixes and the second one took the same time (1.13 s and 1.11 s, eight runs
each). Most likely it was the first read after opening the volume, which takes 0.15 to 0.8 s. Since
f9eedc3 it takes place while the saved scan is loaded, and few changes no longer copy the tree.

### Compared with other programs

Same machine and volume, time of the whole process, from the start to the end.

| Program | Full scan (s) | Peak memory (MiB) | How |
|---|---|---|---|
| Gigasift 91e0bcf | 9.4, 11.4, 11.5 | 405 | `gigasift scan C:\ --full --no-save --json`, in turns with WizTree |
| WizTree 4.35 | 22.0, 22.3, 23.5 | 978 | as administrator, with the export of the first level of folders, without which it cannot be timed |
| TreeSize Free 4.8.1 | 45.0, 45.8, 57.3 | 392 | elevated, until its process stops working; measured five hours earlier |

Without administrator rights Gigasift reads folder by folder: 17.8 s on the same volume, with 607
folders or files it may not read and 5% of the used space unattributed (one run, by hand).

Gigasift has no window yet, so the time to draw one is not in its figures. The peak memory of
WizTree is from an earlier run on the same day.
