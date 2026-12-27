# How the Recycle Bin of Windows behaves

Found out by experiment, because the code that moves files rests on it and Microsoft documents
little of it. Every answer names the test in `crates/unhoard-win/tests/bin.rs` that proves it: the
tests hold Windows to these answers, so a change in Windows makes them fail. They run only on
virtual disks of GitHub's machines, never on anyone's PC:
`gh workflow run virtual-disk.yml --ref <branch> -f only=bin`.

**Where it was tried.** Windows Server 2022 (20348.6019), Windows Server 2025 (26100.34034) and
Windows 11 on ARM (26200.10251), each with NTFS, ReFS and exFAT on a fixed disk of 4 GB, and once
NTFS on 100 GB. Always the built-in administrator, elevated, with Explorer running. The answers
were the same on the three systems unless it is said otherwise.

**What was not tried** is listed at the end. Windows 10 is the most important: for it all this is an
assumption.

## In short

- `IFileOperation` cannot be made safe with its sink. A single file larger than the Bin may hold is
  announced as going to the Bin, the sink agrees, and the file is **deleted for good** with a result
  that says success.
- A move by handle into the folder of the Bin, with a card written by us, lost nothing in any case
  tried. It moves the opened item, all of it or nothing, and Windows lists and restores the entry as
  its own.
- The price is that we must judge by ourselves whether the Bin is there, sound, on, and has room.

## 1. Does `IFileOperation` work elevated, without windows and without a message loop?

**Yes**, from a single-threaded and from a multithreaded COM apartment, with `FOFX_RECYCLEONDELETE`,
`FOF_SILENT`, `FOF_NOCONFIRMATION`, `FOF_NOCONFIRMMKDIR` and `FOF_NOERRORUI` (`first_use`).

"Without windows" holds only while the Bin is sound. With a file in the place of `$RECYCLE.BIN`, NTFS
and ReFS say in advance that they would delete for good (`a_bin_of_our_own`). On exFAT the deletion
did not end in four of the earlier runs, most likely because a window waited for an answer in spite of
all those flags; when it does not wait, it is told in advance too. The test holds only that the file
stays when the sink refuses.

## 2. Does the sink know before something is deleted for good?

**Not always, so it guarantees nothing** (`what_is_lost`). "Told" means that
`TSF_DELETE_RECYCLE_IF_POSSIBLE` is missing in `PreDeleteItem`.

| Case | What the sink sees | If it refuses whatever is not recycled |
|---|---|---|
| Bin off, by the user or by policy; capacity 0 | told | nothing is lost |
| Path of the item itself over 260 characters | told | nothing is lost |
| Extension so long that the new name would not fit (250) | told | nothing is lost |
| Network share, folder made a drive with `subst` | told | nothing is lost |
| Folder larger than the capacity | the folder is announced as recycled, then told for each thing in it | nothing is lost |
| Folder with a path over 260 characters inside | the same | nothing is lost |
| **File larger than the capacity**, also if sparse | **announced as recycled, never told** | **the file is gone**, result `S_OK` |
| Something open inside a folder | announced as recycled, then an error | nothing moves |
| Folder inside that cannot be read | the same | nothing moves |
| Read-only, hidden and system files; junctions, themselves or inside | recycled | recycled; the target of a junction is not touched |
| Path over 260 characters only once in the Bin | recycled | recycled |

- An error returned from `PreDeleteItem` does prevent the deletion of that item and ends the
  operation.
- For the lost file the only sign is `PostDeleteItem` without a new item, when it is too late.
- `FOF_WANTNUKEWARNING` saves the file, but by waiting for the answer to a window, in spite of the
  flags against windows.
- Without a sink that refuses, a folder too large with one file in use loses everything else.
- After `PreDeleteItem` of a folder nothing is looked at again: turning the Bin off, making it
  smaller, making the folder larger or deeper at that moment changes nothing, and the folder is
  recycled (`what_changes_meanwhile`).
- A process keeps the settings of the Bin that it found at its first deletion. So checking the size
  against the registry first does not help either: a file of 2 MB was lost after the capacity had
  been raised from 1 MB to 1000 MB, because the process still used 1 MB (`what_changes_meanwhile`).

## 3. Does `PostDeleteItem` say what arrived? Does the id stay?

**Yes**: the new item is the path of the content in the Bin, right also when two items come from the
same place (`what_arrives`).

The id of the file stays the same on NTFS and ReFS, for a folder and for what it holds. **On exFAT it
changes**, for files and folders alike, with the Shell and by handle: it depends on where the folder
lists the entry. What is inside a moved folder keeps its number there.

## 4. When the Bin is full, do the old entries go?

**Not seen, so when and in which order is unknown** (`when_the_bin_is_full`, `who_makes_room`).

A Bin of 20 MB held 36 MB, and one took two files of 20 MB each, without losing anything. After each
deletion the Shell sets `NeedToPurge` to 1 beside the settings of the volume, also when there is
room: it leaves the clearing to somebody else, later. None of these did it: 10 seconds of waiting, a
process that lives on after its deletion, a deletion with
`SHFileOperation`, one asked of Explorer itself, listing or opening the Bin, a disk with 3 MB left,
and Explorer started again, with 200 seconds to act.

The name of the value says that the clearing exists. So an entry beyond the capacity must be thought
of as one that Windows may drop at any time, together with older ones.

One file may be exactly as large as the capacity; one byte more and it is deleted for good. The
logical size counts.

## 5. Where are capacity and deactivation?

In `HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\BitBucket\Volume\{guid}`, with the GUID
of the volume name `\\?\Volume{guid}\` (`where_the_settings_are`):

| Value | Meaning | If it is missing |
|---|---|---|
| `NukeOnDelete` | 1: the Bin is off | 0 |
| `MaxCapacity` | capacity in megabytes of 2^20 bytes; 0 is as good as off | a tenth of the first 40 GB of the volume and a twentieth of the rest, rounded down |

- The same holds if the whole key is missing. The Shell writes both values the first time it looks at
  the Bin of the volume, which may be just a question (`SHQueryRecycleBinW`).
- The formula gave the right number for volumes of 4 GB, 100 GB (`what_the_size_gives`) and, read
  from the registry of the machines in earlier runs, 150 GB and 256 GB.
- A capacity above that of the formula is accepted.
- `NoRecycleFiles` = 1 in `Software\Microsoft\Windows\CurrentVersion\Policies\Explorer` turns the Bin
  off, in `HKCU` or in `HKLM`. If both have the value, the one of `HKLM` wins, also when it is 0. A
  policy of 0 does not turn on a Bin that is off for the volume.
- `RecycleBinSize`, the policy for the capacity, **changes nothing**, in either place, and its name
  appears in no library of `System32` nor in Explorer on the three systems (`first_use`).

## 6. Does the move work while things are held?

With the Shell and by handle alike (`with_things_held`):

| Held by somebody | Result |
|---|---|
| The folders around, the root, and the folders of the Bin, for listing and without `FILE_SHARE_DELETE` | the item moves; nobody can rename those folders |
| The same with `FILE_READ_ATTRIBUTES` only | **no protection**: the folder can be renamed |
| The item, sharing deletion, or only for its attributes | it moves |
| The item, for reading or deleting, not sharing deletion | sharing violation, nothing moves |
| Anything inside a folder, in any way, even only for its attributes | error (access denied by handle), nothing moves |

The last row holds for our own handles too: what was opened inside a folder must be closed before the
folder is moved.

## 7. What does Windows write, and does it accept an entry of ours?

**Where.** On NTFS and ReFS `$RECYCLE.BIN\<SID of the user>`; on exFAT directly `$RECYCLE.BIN`, the
same for all users. `desktop.ini` is beside the entries; without it everything still works.

**What.** Two names with the same six random letters or digits and the extension of the original:
`$Rxxxxxx.ext` is the item itself, renamed; `$Ixxxxxx.ext` is its card, little-endian:

| Offset | Size | Content |
|---|---|---|
| 0 | 8 | version, 2 |
| 8 | 8 | size in bytes: of a folder, of all it holds |
| 16 | 8 | time of the deletion, as `FILETIME` |
| 24 | 4 | length of the path in UTF-16 units, the final zero included |
| 28 | | original path in UTF-16, with a final zero |

The path is the one that was asked for: through a folder where the volume is mounted, it is that one
(`other_ways_to_the_disk`).

**An entry of ours is recognised** (`an_entry_of_our_own`, `moved_by_handle`). Moved by handle, with
our card, it is listed by Explorer with its name, original folder and size, counted by
`SHQueryRecycleBinW`, removed by emptying the Bin, and restored by the command of Explorer, also when
the original folder is no longer there. This held for every case of question 2 but the share, which
was not tried: files over the capacity, long paths, long extension (left out of the new name),
read-only, junctions, unreadable folders, Bin turned off. Either the whole item moved or, with
something open, nothing.

- `FileRenameInfo` works everywhere. `FileRenameInfoEx` is refused by exFAT with "invalid parameter".
- Without the flag to replace, a name that is taken is an error and stays what it is.
- `SetFileInformationByHandle` did not take a name relative to an opened folder: seen in an earlier
  run, with no test that holds it.

**Interrupted writes.** Explorer lists an entry only if the card is whole and the content is there:

| Left on the disk | Listed | Emptying the Bin removes it |
|---|---|---|
| card only | no | no |
| content only | no | no |
| content with a card that is empty, cut short or all zeros | no | no |

So the card goes first and the content after it: an interruption then leaves a useless card, never a
content that nobody can see. Restoring leaves the card behind also for entries of the Shell: a card
without content is normal and does not count as room taken.

**The folder must be as Windows makes it** (`a_bin_of_our_own`). On NTFS and ReFS the folder of the
user is protected from inheritance and gives full access to Administrators, SYSTEM and the user, and
to nobody else. With inherited access, or with one entry more, Windows takes the Bin for damaged:
entries in it are neither listed nor restored, further deletions are for good, and
`SHQueryRecycleBinW` fails or does not return. The access of the outer folder does not matter so much:
with an entry more everything worked. On exFAT there is no access to compare.

If the folder is missing, `SHQueryRecycleBinW` for the root makes it, the right way (`first_use`). It
answers `0x80070003` for a share and for a `subst` drive, which have no Bin
(`other_ways_to_the_disk`), and on NTFS and ReFS also when a file is in the place of the Bin. In that
last case on exFAT it does not return.

**Access of the items.** The Shell works out again what the item inherits, so that in the Bin only
Administrators, SYSTEM and the user can open it, and does the same on restoring (`what_arrives`). A
move by handle leaves the access as it was, and after Explorer restores the item it is again the
same (`an_entry_of_our_own`). So whoever could read a file before still has the right to while it is
in the Bin, although the folder around it cannot be listed. Where the disk does not mark access as
inherited, as at the root of a new volume, Explorer gives back the same access, cut off from the
folder around it: seen in an earlier run, with no test that holds it.

## What a move by handle must do

1. Refuse any volume that is not a local fixed disk with NTFS, ReFS or exFAT.
2. If the folder of the user is missing, let `SHQueryRecycleBinW` make it. **If it is there, check it
   before any call to the Shell**, which may wait for an answer on a damaged Bin. If its access is not
   exactly the one above, `NoBin::Unknown`.
3. Read the policies and the two values at each move, never from memory.
4. Count as room taken the sizes in the cards whose content is there, and refuse with
   `NoBin::Full` if the item does not fit, with a margin.
5. Hold the folders around and that of the Bin for listing, without `FILE_SHARE_DELETE`; hold the item
   with `DELETE`, sharing neither writing nor deletion; close everything inside it.
6. Write a new card, flush it, rename without replacing. If the rename fails, remove the card.

## Not tried

- **Windows 10**, and Windows 11 on x64.
- A process without administrator rights, an administrator other than the owner of the session, and a
  user whose session is not the one Explorer runs in.
- Removable and network drives (only a share of the same machine), encrypted volumes, FAT32.
- Files that are only in the cloud, or in a folder that a cloud program looks after.
- Known folders, such as Documents, moved to another disk: Windows may keep other settings for them.
- Storage Sense, Disk Cleanup, and what happens at the next sign-in: any of them may clear the Bin.
  Disk Cleanup was started and changed nothing, but there was no proof that it had really run.
- Whether open windows of Explorer and the icon of the Bin notice an entry of ours by themselves.
- A loss of power during the move.

## Decision

**Items go to the Bin by a move of the opened handle, with a card of ours, under the six conditions
above.** `IFileOperation` is not used, not even as a fallback.

- `IFileOperation` answers questions 1, 3 and 6 as we need and keeps to the format of Windows by
  itself. It fails question 2: one case, but a loss for good that nothing announces, and our own check
  of the size cannot close it, because the process may use a capacity it read earlier.
- With the move by handle no way was found to lose anything, and the item moved is the one that was
  opened and checked.
- An item that does not fit is refused, never moved beyond the capacity: Windows may drop such an
  entry, and older ones with it, whenever it likes.
- The price is a format that Microsoft does not document. Whatever differs from what is described
  here (version of the card, access of the folder, kind of volume) is refused with `NoBin::Unknown`,
  and the tests are repeated on new versions of Windows.
- Windows 10 and a user without administrator rights are tried by hand, on a folder made for it,
  before the first release that moves anything.
