# Gigasift

Gigasift is a disk space analyzer: it shows what takes up the space on a disk and helps you get it
back. It moves things to the Recycle Bin, can zip folders, and finds files with the same content.

**Status: in development.** Gigasift runs on Windows. Build it from source.

## Build

You need Windows and Rust. The Rust version is pinned in `rust-toolchain.toml`.

```sh
cargo build --release -p gigasift
```

The program is then `target\release\gigasift.exe`. The examples below call it `gigasift`.

## Window

Run `cargo run --release -p gigasift-ui` on Windows. The window scans a drive or folder and lets
you browse, sort, search and refresh the results, as a list or as a map where everything is as
large as the space it takes up. It suggests what can go, finds duplicates, and lists the installed
programs with the space they take and when they were last used.

Select what you want to remove, then `Review and free` shows the list before anything happens.
Items go to the Recycle Bin, or are zipped first. Deleting for good is always a separate question.

A program is removed by its own uninstaller, one at a time, and only after you confirm. The window
waits for it, then says how much space it freed and lists the folders it left, if any.

The settings hold the theme, the thresholds of the suggestions and of the little-used programs, what
is never suggested, and how far the change journal of Windows can grow. They do not change the
commands below.

`Compress…`, in the menu of a folder and on the page of the programs, makes files smaller where they
are, without removing anything. The suggestions name the programs for which that is worth it. It
always asks first, with the space it expects to free, and `Restore to normal size…` brings the files back.

Windows asks for administrator rights so Gigasift can read the file index on local NTFS drives.
If you decline, the window stays open and scans folder by folder. It can only read folders your
account can access.

## Commands

`gigasift --help` lists every command and option. Most commands take `--json`: see
[docs/json.md](docs/json.md). The outputs below are shortened.

A path must name one file or folder: `*` and `?` are not expanded.

### volumes

Lists the drives and how full they are.

```text
> gigasift volumes
ROOT  LABEL   FILE SYSTEM  KIND   DISK      TOTAL       FREE
C:\   System  NTFS         fixed  SSD   500.0 GiB  120.0 GiB
D:\   Data    NTFS         fixed  HDD     2.0 TiB  800.0 GiB
```

### scan

Measures a drive or a folder and lists what takes the most space. The scan is saved, so that the
next one of the same drive can be faster; `--no-save` turns that off, and `--full` ignores what
was saved. Only `scan` has these two: `suggest` and `duplicates` use a saved scan and save theirs.

```text
> gigasift scan D:\demo --top 3
Scanned D:\demo in 0.0 s

Method        folder by folder
Size on disk  18.7 MiB
File sizes    18.7 MiB
Files         10
Folders       6

Largest entries:
     8.7 MiB  D:\demo\backup
     5.0 MiB  D:\demo\site
     5.0 MiB  D:\demo\videos
```

### suggest

Tells what could be removed and why. It removes nothing. For each suggestion it names the 5 largest
paths, or as many as `--top` says. On a cloud drive nothing is suggested, as deleting there also
deletes from the cloud; `duplicates` searches such a drive like any other.

What is synced is never proposed as safe, only for you to judge: deleting it here deletes it on your
other devices too. Nothing is proposed that `delete` or `zip` would refuse, and no zip where one
with the name of the folder is already there. Of a temporary folder only what lies directly in it
counts as temporary files: a folder further down that you look at is judged like any other. The
estimates of the zips have one minute together, and what was not estimated is counted.

On the NTFS disks of this PC it then names the folders of programs and games of at least 1 GiB that
`compress` would make at least 15% smaller. They go on working, and nothing is removed, so they are
in no sum. These estimates have one more minute together.

```text
> gigasift suggest D:\demo
Only this folder was looked at, not a whole volume: temporary files, the Recycle Bin, caches and the like outside it are not judged.

Safe to delete: 5.0 MiB

  files a project can build again, 5.0 MiB
    folders that can be built again, not in Git, of a Node project unchanged for more than 30 days, with its versions pinned or needing none, last changed 348 days ago
    goes to the Recycle Bin, free once you empty it; build or install again before working on the project
      D:\demo\site\node_modules

Nothing was removed.
To delete what is proposed for deletion:
  gigasift delete <path>
To look for copies of the same content:
  gigasift duplicates <drive or folder>
```

### duplicates

Finds files and folders with the same content. In each group one copy is proposed to stay, marked
with `*`. Files under 1 MiB are left out unless `--min-size` says otherwise, and the 20 groups that
give back the most are listed unless `--top` does. What tools keep inside projects, such as
`node_modules`, build folders and `.git`, is not searched, unless it is the folder you give or one
inside it.

```text
> gigasift duplicates D:\demo
1. 2 files of 3.0 MiB each, at most 3.0 MiB recoverable
  * D:\demo\backup\holiday.mp4  (proposed to stay: it lies in the fewest folders, or has the shortest name, or comes first by name)
    D:\demo\videos\holiday.mp4

2 groups, at most 5.0 MiB recoverable in all
```

### duplicates --delete

Asks which copy of each group stays, then lists the others and asks before it moves them to the
Recycle Bin. It needs a terminal, as a person chooses: `--yes` is refused. It asks about the groups
that would be listed. A copy that may not be removed stays, and says why. A group that lies in or
around what was already chosen is left for a further run.

```text
> gigasift duplicates D:\demo --delete
1. 2 files of 3.0 MiB each, at most 3.0 MiB recoverable
  1  D:\demo\backup\holiday.mp4  (proposed to stay: ...)
  2  D:\demo\videos\holiday.mp4

Which copy stays? Type its number, Enter to skip this group, or q to choose no more.
```

### delete

Moves files and folders to the Recycle Bin. It first lists what it would move and asks you to type
`yes`.

```text
> gigasift delete D:\demo\videos D:\demo\nothing C:\Windows --dry-run
To the Recycle Bin:
     5.0 MiB       2 files  D:\demo\videos

Left as it is:
  D:\demo\nothing
      there is nothing by this path
  C:\Windows
      it is, or is inside, a protected system file or folder

1 item, 5.0 MiB to the Recycle Bin. This frees no space until the Recycle Bin is emptied.
Dry run: nothing was done.
```

### zip

Makes a zip beside each folder, checks it, and only then moves the folder to the Recycle Bin. A
file that already has the name of the zip is never replaced. A zip does not keep owners,
permissions, or whether a file is read-only or hidden. A folder with something a zip cannot keep
is refused. So is every folder on a network drive, and on a disk that keeps no time of the last
change of a file, such as exFAT or FAT32: there a folder cannot be checked against its zip.

Where the zip was written and the folder stayed, it says whether the zip can be relied on. It gives
the command to remove the folder only where the zip was checked against it and only the Recycle
Bin did not take it.

```text
> gigasift zip D:\demo\backup --dry-run
To zip. Each folder goes to the Recycle Bin after its zip has been checked:
     8.7 MiB       5 files  D:\demo\backup
                            zip: D:\demo\backup.zip, about 6.2 MiB, saves about 2.5 MiB

1 item, 8.7 MiB. About 6.2 MiB of zips will be written. The folders go to the Recycle Bin, so their space is free only once it is emptied.
A zip does not keep owners, permissions, or whether a file is read-only or hidden.
Dry run: nothing was done.
```

### Compressing in place

`gigasift compress` makes files smaller where they are. Windows gives whoever opens them what was
there before, so programs and games go on working. It suits what is large and seldom changes: a
file that a program writes to goes back to its full size.

```text
> gigasift compress D:\demo\app
To compress where it is:
  D:\demo\app
      2888 files, 808.0 MiB on the disk: about 464.5 MiB once compressed, 343.5 MiB less
      left as they are: 3286 too small
Compress these files? They open as before. Type yes to go on.
```

`gigasift decompress` brings them back. Folders of Windows, synced folders and whole disks are
refused, and only NTFS disks of this PC can do it. See
[what Gigasift decided](docs/compression-decisions.md), with the sizes and speeds measured.

### programs

Lists the installed programs and Store apps with the space they take and when they were last used.
It reads only. `--little-used` lists those of at least 500 MiB last used 90 days ago or more, and
`--components` adds what other programs need, such as shared libraries and drivers.

The space is measured on the folder of each program. Where that is not known, or is shared, it is
what the program says. The last use comes from traces that Windows keeps for itself, so many
programs have none, and that does not mean they were never used.

```text
> gigasift programs --top 3
              SPACE  LAST USED     PROGRAM
            3.0 GiB  2026-06-15    Lantern 2.1, Kite Works
   declared 1.0 GiB  not detected  Atelier 4.0, North Pier
          200.5 MiB  2026-12-31    Harbour 1.3, Kite Works
and 40 more
```

#### programs uninstall

Starts the uninstaller of a program, by its whole name, and waits until the program is gone. It
always asks first, so it needs a terminal. The uninstaller shows its own windows and decides what
goes. It starts with your normal rights, also when Gigasift runs as administrator, and asks for more
if it needs them. Store apps are removed by Windows, with their data.

An uninstaller that is closed tells nobody: press Ctrl+C to stop waiting. At the end, folders that
only that program used are named with the command that moves them to the Recycle Bin. It ends with
`0` if the program is gone, `3` if it is still installed and `4` if it was not confirmed.

### log

Lists what Gigasift did, the newest first.

```text
> gigasift log
2026-12-29 15:08     1.0 MiB  D:\demo\old.iso
    delete for good from the Recycle Bin, which cannot be undone: deleted for good
2026-12-29 15:05     1.0 MiB  D:\demo\old.iso
    move to the Recycle Bin: moved to the Recycle Bin, its space is not free yet
```

## Safety

`delete`, `zip` and `duplicates --delete` follow the same rules.

- **The list comes first.** Everything that will happen is listed before the question.
- **The Recycle Bin is the default.** What is there can be restored as usual. Its space is free
  only once the Recycle Bin is emptied.
- **What the Recycle Bin cannot take stays where it is**, for example because it is too large or
  only in the cloud.
- **`--permanently`** moves to the Recycle Bin first. Then it asks whether to delete for good what
  is there from this command, and, but for `zip`, what the Recycle Bin did not take. Each answer
  must be `delete forever`. It needs a terminal.
  On some disks, such as exFAT, what goes to the Recycle Bin cannot be found there again. It does
  not ask about that: the list and the results say that it stays there, and emptying the Recycle
  Bin frees it. The command then exits with 3, and so does its dry run.
- **`--dry-run`** shows the list and does nothing.
- **`--yes`** asks nothing. It does nothing at all if a path is missing or refused, if something
  has a warning (a synced folder, content that may be only in the cloud), or if a drive lacks room
  for the zips. It cannot be used with `--permanently` or with `duplicates --delete`.
- **Without a terminal and without `--yes`**, nothing is done.
- **Ctrl+C** stops as soon as it can. What was already done stays done.

Never removed:

- the root of a drive or of a volume;
- the files of Windows, but for what is in its `Temp`, `Minidump` and `LiveKernelReports`, and
  `MEMORY.DMP`;
- installed programs under `Program Files`: their uninstaller removes them;
- folders of other users;
- the Recycle Bin and the other folders Windows keeps for itself on a drive;
- Gigasift and its data.

Some folders stay while what is in them may go: among them `Users`, your profile, `AppData`,
`ProgramData`, `Program Files`, Desktop, Documents, Downloads, Pictures, Music and Videos. What
holds something protected is refused too. For a link, only the link is removed, never its target.

Synced folders are not protected: you get a warning, as removing there also removes from the cloud.

The handling of the Recycle Bin is tested on Windows Server 2022 and 2025 and on Windows 11 on
ARM. On Windows 10 it has had only a short trial by hand, on a local NTFS drive: see
[docs/recycle-bin.md](docs/recycle-bin.md).

## Names that end in a dot or a space

Windows reads `D:\old.` as `D:\old`, so Gigasift takes no name that ends in a dot or a space as it
is typed: it says so instead of choosing one of the two. `scan`, `suggest` and `duplicates` read such
a name written with `\\?\` before the whole path, as in `\\?\D:\old.`. `delete`, `zip` and
`duplicates --delete` do not remove or zip anything by such a name, nor what lies in a folder with
one, however it is written: most of Windows drops the ending and finds another file by it. `suggest`
proposes none of it, and `duplicates --delete` shows such a copy as one that stays, which cannot be
the copy that the others are compared with. A path that the Windows Gigasift runs on would read as
another one, as with such a name or, in some versions, that of a device such as `CON`, is printed with
`\\?\` in front.

## With and without administrator rights

Gigasift runs without them. Run as administrator, on a local NTFS drive, it reads the file index
of the drive instead of going folder by folder.

| On one system drive of about 2.5 million entries | As administrator | Without |
|---|---|---|
| Full scan | 9.85 s (median of six) | 17.8 s (one run) |
| Folders and files that could not be read | not given | 607 |
| Used space that no entry accounts for | 0.74% | 5% |

These numbers come from [docs/bench.md](docs/bench.md), which says how they were measured.

Without the file index, or if something could not be read, Gigasift cannot know every name of a
file. What `duplicates` says can be recovered, the question about deleting for good and the sum
of what was freed then say "at most".

## Exit codes

| Code | Meaning |
|---|---|
| 0 | Done. |
| 1 | Failed: there is no result, or nothing was done. |
| 2 | The command line was wrong. |
| 3 | Partly done. |
| 4 | Not confirmed, or stopped with Ctrl+C. |

Not every command uses every code:

| Command | 0 | 1 | 2 | 3 | 4 |
|---|---|---|---|---|---|
| `volumes`, `log` | yes | yes | yes | | |
| `scan`, `suggest`, `duplicates` | yes | yes | yes | | stopped |
| `delete`, `zip`, `duplicates --delete` | yes | yes | yes | yes | yes |

For `delete`, `zip` and `duplicates --delete`:

A dry run exits as the real run would if all of it went well, so `--dry-run --yes` exits with 1 or
4 where `--yes` would not go on.

| Code | When |
|---|---|
| 0 | All that was asked was done, also if a question about deleting for good was answered with no. A dry run of such a run. |
| 1 | Nothing was done: every item failed, was refused, was not taken by the Recycle Bin or is missing. `--yes` with something missing or refused. A dry run with nothing on its list. |
| 2 | Also: `--permanently` without a terminal (not with `--dry-run`), `--yes` with `--permanently`, `*` or `?` in a path (also for `scan`, `suggest` and `duplicates`), `duplicates --delete` without a terminal. |
| 3 | Some was done and some not, or the log lacks some of it. A dry run that lists something, with something else missing or refused. |
| 4 | The answer was not `yes`, there is no terminal to answer at, `--yes` met a warning or too little room for the zips, nothing was moved and the question about deleting for good was answered with no, or Ctrl+C left something undone. |

`duplicates` exits with 0 also if some files could not be read; it says how many.

## Develop

```sh
cargo test --workspace
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
```

CI runs the tests with [cargo-nextest](https://nexte.st/): `cargo nextest run --workspace`.

Once per clone, to refuse commits with unformatted Rust:

```sh
git config core.hooksPath .githooks
```

## Documents

- [docs/json.md](docs/json.md): the JSON output, for scripts.
- [docs/bench.md](docs/bench.md): speed and memory.
- [docs/recycle-bin.md](docs/recycle-bin.md): how the Recycle Bin of Windows behaves.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT), at your option.
