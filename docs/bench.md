# Benchmarks

## How to run

From an administrator terminal, in the repository:

```sh
cargo xtask bench C:
```

`C:` is the root of the NTFS volume to measure. The command builds the release of `unhoard`
and runs it as a new process for every measure. It does one round that is reported apart and
then five measured ones; `--rounds N` changes the five. Progress goes to standard error, the
results to standard output as Markdown tables, with no names of files or folders.

Without administrator rights it stops with exit code 2.

For numbers worth keeping, close other programs and do not use the PC while it runs.

### What it writes

- The saved scans go to a folder of the benchmark in the temporary folder, never to
  `%LOCALAPPDATA%\Unhoard`. They hold the names of the files, so they are removed at the end,
  also after an error or Ctrl+C.
- The 10,000 small files are made in the same folder if the temporary folder is on the measured
  volume, otherwise in a new folder at the root of that volume, and removed too.
- If the temporary folder is on a volume without access lists (FAT32, exFAT) or on a server,
  the saved scans too go in the folder at the root of the measured volume.
- A run that is killed leaves its `unhoard-bench-*` folder behind; the next run removes it.
  The saved scans in it are readable only by the user who ran the benchmark, SYSTEM and the
  administrators: the folders and files that hold them get their own access list, which
  inherits nothing.

## Rounds

Every round runs one measure of each kind, so that a busy moment does not fall on one kind
alone:

1. the read of the file table and a full scan, taking turns at going first;
2. a reopening of the scan just saved, with nothing changed by the benchmark;
3. 10,000 files are created and then deleted;
4. a second reopening, which has them in the change journal.

Median, minimum and maximum are those of the measured rounds. The first round is apart because
the program itself is not yet in the file cache; the volume is always read without the cache.

## What the numbers mean

| Measure | Meaning |
|---|---|
| Read of the file table, time | `unhoard bench-read`: opening the volume and reading its file table with the plan of a scan (same handle, reads at a time and gap limit), making nothing of the data |
| scan | Full scan, from the start until the tree is ready in memory; saving is not in it |
| save | Writing the saved scan |
| load | Reading the saved scan |
| refresh | Applying the change journal to the loaded tree |
| until ready | From the start of a reopening until the tree is up to date: what the user waits for |
| whole process | From starting the program to its end, printing and saving included |
| peak memory | Largest working set of the process |
| Entries | Files and folders in the tree of a full scan |
| File table read | Bytes read by `bench-read` |
| Saved scan | Size of the saved file |
| Tree bytes per entry | Memory the tree holds, names included, divided by the entries |
| Unattributed share | Space Windows counts as used that no entry accounts for, over the used space |

The goals are checked on the medians: full scan 10 s or less and at most 1.2 times the read
alone, reopening 1 s or less, 120 bytes per entry or less (with names of 24 bytes on average),
unattributed space 1% or less.

## Results

None yet.

| Date | Commit | Machine | Read (s) | Full scan (s) | Reopen (s) | Reopen after 10,000 files (s) | Peak memory (MiB) | Bytes per entry | Unattributed | Goals missed |
|---|---|---|---|---|---|---|---|---|---|---|
|  |  |  |  |  |  |  |  |  |  |  |
