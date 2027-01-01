# Compressing in place: what Windows does and what Gigasift decided

Measured on Windows 10 22H2 and NTFS, on copies of a program folder of 800 MB and 6,000 files. The
figures are for orientation: they change with the files and the disk.

## How it works

Windows can hold the content of a file compressed in a hidden stream of the file, and give whoever
opens it what was there before. It does so for its own programs, and `compact /exe` does it for
others. Gigasift asks Windows for the same, without running `compact`: 8 seconds instead of 50.

- The content, the dates, the attributes, the id, the other names and the other streams of a file
  stay as they are.
- A file that is opened to write is brought back to its full size by Windows, even if nothing is
  then written. An update of a program so undoes the compression of what it replaces. Nothing else
  happens, and it can be compressed again.
- A file is as it was or wholly compressed: a run that is killed leaves none in between.
- Only NTFS can, and only on a disk of this PC.

## The method

| Method | Size, of 808 MB |
|---|---|
| XPRESS, 4 KiB | 487 MB |
| XPRESS, 8 KiB | 457 MB |
| XPRESS, 16 KiB | 441 MB |
| LZX | 355 MB |

Gigasift uses XPRESS with 8 KiB. LZX is smaller, but it was made for files that are hardly ever
read, as it costs the processor more at each read.

Files are done one at a time. On an SSD four at once took 3.8 seconds instead of 5.0, and eight
4.3: too little to load the disk and the processor so much more while the user works.

Reading without the cache of Windows, from a SATA SSD, the middle of four turns each:

| | Plain | Compressed |
|---|---|---|
| Files over 1 MB, 1 MiB at a time | 407 MB/s | 379 MB/s |
| Files over 1 MB, 64 KiB at a time | 253 MB/s | 203 MB/s |
| Smaller files | 146 MB/s | 103 MB/s |

Single turns differ by up to a fifth, and the smaller files by more. So programs open about as
before, and what reads many small pieces can be somewhat slower. A faster disk was not measured:
there the difference can be larger.

## What is left as it is

- Files of 4 KiB or less: they would not take less space.
- Files compressed already, in either way of Windows. The older way would be lost when the file is
  brought back.
- Encrypted and sparse files, which Windows does not compress so, and files in the cloud.
- Drivers (`.sys`): Windows can need them before it can read what is compressed.
- Files that a program holds open for writing, and files that the user has no right to change.
  Windows checks neither: with only the right to read, it compresses. Gigasift opens each file with
  the right to change its attributes and lets no one else write meanwhile.
- Files that are not as the scan saw them.
- What does not get smaller: Windows says so and changes nothing.

Folders of Windows, whole disks, `Program Files` as a whole, other users' folders, synced folders
and the data of Gigasift are refused. A folder inside `Program Files` is not: programs go on
working, which is the point.

## What is suggested

Only folders of programs and games: what lies directly in `Program Files` and in the folder of this
user's programs, in the folders of the known game stores up to four levels below the root, and the
folders of the installed programs. A document folder would gain as much, but there a zip or a
deletion is often the better answer, and that is what the other suggestions are for.

- At least 1 GiB on the disk, and at least 15% less once compressed. The window can change both.
- What is compressed already counts for what it takes now, so it does not come up again.
- Of a folder in another only one is proposed: those inside if they hold at least half of it, or
  else the outer one. So games are named one by one, and a program is not proposed in pieces.
- The estimates begin once the other suggestions are there, the largest folder first, and have one
  minute together. What they would save is in no sum, as nothing is removed.
- A program that was not used for long is marked: uninstalling it gives back more.

On a PC with 16 such folders, 37 GiB in all, the estimates took about 2 seconds with the files in
the cache of Windows.

## Figures

- The estimate compresses up to 400 samples of 8 KiB and adds a tenth, as the method of Windows
  makes files about that much larger than the one used to guess. On the folder above it was off by
  less than 2 points in 100.
- What was freed is never the estimate: each file is measured before and after. NTFS keeps room
  aside for a file just brought back until it is closed, which is not counted.
- Bringing files back needs room. Gigasift does not begin without that room and 1 GiB more, and
  checks it again before each file.
