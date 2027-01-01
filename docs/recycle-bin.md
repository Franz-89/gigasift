# How the Recycle Bin of Windows behaves

Found out by experiment, because the code that moves files rests on it and Microsoft documents
little of it. Every answer names the test in `crates/gigasift-win/tests/bin.rs` that proves it: the
tests hold Windows to these answers, so a change in Windows makes them fail. What was only seen,
with no test that holds it, says so. The tests run only on virtual disks of GitHub's machines, never
on anyone's PC: `gh workflow run virtual-disk.yml --ref <branch> -f only=bin`.

**Where it was tried.** Windows Server 2022 (20348.6019), Windows Server 2025 (26100.34034) and
Windows 11 on ARM (26200.10251), each with NTFS, ReFS and exFAT on a fixed disk of 4 GB, and once
NTFS on 100 GB. The built-in administrator, elevated, with Explorer running, and one test without
those rights (`without_rights`). The answers were the same on the three systems unless it is said
otherwise.

**What was not tried** is listed at the end. Windows 10 is the most important: none of these experiments ran on it, so for it what
follows is an assumption. Only a few ordinary moves were tried there by hand.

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

"Without windows" holds only while the Bin is sound. With a file in the place of `$RECYCLE.BIN`, on
NTFS and ReFS the sink is told that the item would be deleted for good
(`something_in_the_place_of_the_bin`). On exFAT the deletion did not end in four earlier runs, most
likely because a window waited for an answer in spite of all those flags, and was told in advance in
others: seen, with no test that holds it. The test holds that the file stays when the sink refuses.

## 2. Does the sink know before something is deleted for good?

**Not always, so it guarantees nothing** (`what_is_lost`, and `other_ways_to_the_disk` for `subst`).
"Told" means that `TSF_DELETE_RECYCLE_IF_POSSIBLE` is missing in `PreDeleteItem`.

| Case | What the sink sees | If it refuses whatever is not recycled |
|---|---|---|
| Bin off, by the user or by policy; capacity 0 | told | nothing is lost |
| Path of the item itself over 260 characters | told | nothing is lost |
| Extension so long that the new name would not fit (250) | told | nothing is lost |
| Network share, folder made a drive with `subst` | told | nothing is lost |
| Folder larger than the capacity | the folder is announced as recycled, then told for each thing in it | nothing is lost |
| Folder with a path over 260 characters inside | the same | nothing is lost |
| **File larger than the capacity**, also if sparse | **announced as recycled, never told** | **the file is gone**, result `S_OK` |
| The file open without sharing deletion, or anything open inside a folder | announced as recycled, then an error in `PostDeleteItem`; the operation says `S_OK`, and only `GetAnyOperationsAborted` tells | nothing moves |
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

The id of the file stays the same on NTFS and ReFS, for a folder and for what it holds. **On exFAT
it changes**, for files and folders alike, with the Shell and by handle: it depends on where the
folder lists the entry. What is inside a moved folder keeps its number there.

## 4. When the Bin is full, do the old entries go?

**Not seen, so when and in which order is unknown** (`when_the_bin_is_full`, `who_makes_room`).

A Bin of 20 MB held 36 MB, and one took two files of 20 MB each, without losing anything. After each
deletion the Shell sets `NeedToPurge` to 1 beside the settings of the volume, also when there is
room (`first_use`): it leaves the clearing to somebody else, later. None of these did it: 10 seconds
of waiting, a process that lives on after its deletion, a deletion with `SHFileOperation`, one asked
of Explorer itself, listing or opening the Bin, an almost full disk (3 MB left on NTFS and exFAT, up
to 41 MB on ReFS), and Explorer started again, with 200 seconds to act.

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

- The same holds if the whole key is missing. The Shell writes both values the first time it looks
  at the Bin of the volume, which may be just a question (`SHQueryRecycleBinW`).
- The formula gave the right number for volumes of 4 GB, 100 GB (`what_the_size_gives`) and, read
  from the registry of the machines in earlier runs, 150 GB and 256 GB.
- A capacity above that of the formula is accepted.
- `NoRecycleFiles` = 1 in `Software\Microsoft\Windows\CurrentVersion\Policies\Explorer` turns the
  Bin off, in `HKCU` or in `HKLM`. If both have the value, the one of `HKLM` wins, also when it is
  0. A policy of 0, in either place, does not turn on a Bin that is off for the volume.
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

The last row holds for our own handles too: what was opened inside a folder must be closed before
the folder is moved.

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

The path in the cards of Windows is the one that was asked for: through a folder where the volume is
mounted, it is that one (`other_ways_to_the_disk`).

**An entry of ours is recognised** (`an_entry_of_our_own`, `moved_by_handle`). Moved by handle, with
our card, it is listed by Explorer with its name, original folder and size, counted by
`SHQueryRecycleBinW`, removed by emptying the Bin, and restored by the command of Explorer, also
when the original folder is no longer there. This held for every case of question 2 but the share,
which was not tried: files over the capacity, long paths, long extension (left out of the new name),
read-only, junctions, unreadable folders, Bin turned off. Either the whole item moved or, with
something open, nothing.

- `FileRenameInfo` works everywhere. `FileRenameInfoEx` is refused by exFAT with "invalid
  parameter".
- Without the flag to replace, a name that is taken is an error and stays what it is.
- `SetFileInformationByHandle` does not take a name relative to an opened folder,
  `NtSetInformationFile` does (`the_folders_of_the_bin_stay`).

**Interrupted writes.** Explorer lists an entry only if the card is whole and the content is there:

| Left on the disk | Listed | Emptying the Bin removes it |
|---|---|---|
| card only | no | no |
| content only | no | no |
| content with a card that is empty, cut short or all zeros | no | no |

So the card goes first and the content after it: an interruption then leaves a useless card, never a
content that nobody can see. Restoring leaves the card behind also for entries of the Shell: a card
without content is normal and does not count as room taken.

**Cards of other versions**, each with its content (`cards_of_other_kinds`):

| Card | Listed | Restored | Emptying the Bin removes it |
|---|---|---|---|
| version 1, as before Windows 10: no length, always 260 characters of path | yes | yes | yes |
| version 2 with something after the path | yes | yes | yes |
| version 3 | with its size, without name and place | **no: the process that asks crashes** | yes |
| version 0 | no | no | no |

All of them stay when something else is deleted, and Windows goes on using the Bin. A card of
version 1 is therefore nothing strange, but one that a Bin in use since Windows 8.1 or earlier may
still hold.

**The folder must be as Windows makes it** (`a_bin_of_our_own`). On NTFS and ReFS the folder of the
user is protected from inheritance and gives full access to Administrators, SYSTEM and the user, and
to nobody else; the order of the three does not matter: Windows took each of the six as its own.
With inherited access, or with one entry more, Windows takes the Bin for damaged: entries in it are
neither listed nor restored, further deletions are for good, and `SHQueryRecycleBinW` fails or does
not return. The access of the outer folder does not matter so much: with an entry more everything
worked. On exFAT there is no access to compare.

If the folder is missing, `SHQueryRecycleBinW` for the root makes it, the right way (`first_use`).
It answers `0x80070003` for a share and for a `subst` drive, which have no Bin
(`other_ways_to_the_disk`).

**Something else in the place of a folder of the Bin** (`something_in_the_place_of_the_bin`). Links
and junctions, on NTFS and ReFS, led to a folder with the same access as the real one:

| In the place of | is | `SHQueryRecycleBinW` | A move by handle that does not look |
|---|---|---|---|
| `$RECYCLE.BIN` | a file | `0x80070003`; on exFAT, asked with the letter, it does not return | fails |
| `$RECYCLE.BIN` | a junction or a link | works: Windows follows it, recycles and restores through it | ends in the other folder, listed and restored |
| the folder of the user | a file | `0x80004005` | fails |
| the folder of the user | a junction or a link | `0x80004005`; further deletions are for good | **ends in the other folder, neither listed nor restored** |

Opened itself, with `FILE_FLAG_OPEN_REPARSE_POINT`, each of them tells that it is no real folder.

**Access of the items.** The Shell works out again what the item inherits, so that in the Bin this
is only the access of Administrators, SYSTEM and the user. What was given to the item itself stays.
On restoring, the item has again the access it had (`what_arrives`). A move by handle leaves the
access as it was, and after Explorer restores the item it is again the same (`an_entry_of_our_own`).
So whoever could read a file before still has the right to while it is in the Bin, although the
folder around it cannot be listed. Where the disk does not mark access as inherited, as at the root
of a new volume, Explorer gives back the same access, cut off from the folder around it: seen in an
earlier run, with no test that holds it.

**Without administrator rights** (`without_rights`) the move by handle works the same. It was tried
with the same user and a token without the rights of the administrators, as a program has that was
not started as administrator. The entries are listed, counted and restored, both in a Bin that the
elevated process had made and in one made without rights. The user then owns the card, as with an
entry of the Shell, and also the folder if it was made without rights, while one that the elevated
process made belongs to Administrators; the access list is the same. So the owner of the folder says
nothing about whether it is sound. An item that the user may not delete cannot be opened for the
move, and stays.

## What a move by handle must do

In this order, and all of it again at each move, as nothing found earlier is still true. Whatever is
refused stays where it is, and nothing is written before step 9, but for the folders of the Bin that
Windows makes in step 6. The test `all_the_steps_in_order` goes through it, for a file and for a
folder with something inside, with the Bin missing, half there and whole. It leaves out step 2.

1. **The item is on a local fixed disk with NTFS, ReFS or exFAT**, asked of the volume of the opened
   item and not of the letter in its path: a `subst` letter hides which disk it is, and Windows has
   no Bin for such a letter or for a share (`other_ways_to_the_disk`). Otherwise `NoBin::Unknown`.
2. **The user of the process is the owner of the session.** Elevated with the account of somebody
   else, the item would go to the Bin of that account, where the person at the PC neither sees nor
   restores it. Otherwise `NoBin::Unknown`. Not tried: it follows from the folder being that of the
   user of the process. So a thread that acts for another user is refused before anything else:
   the settings, the folder and the rights could be of two accounts.
3. **The item is held**, itself and not what a link points to, sharing neither writing nor deletion,
   until the end. See that it is the item of step 1, by volume and file number, or something else
   came in its place meanwhile. From here on nobody writes to it, renames it or replaces it.
   **Whatever the later steps ask about the item, its place, size, content and cloud state, they ask
   through this grip**: what was read before it may have changed since. If somebody has it open for
   writing, it cannot be held, and stays. A folder is held only itself: files in it can still be
   added, written to and removed.
4. **The real place is known, and stays** (`the_place_is_asked_twice`). It is what the card will
   say.
   - Ask the grip for it (`GetFinalPathNameByHandleW`), without `\\?\` in front.
   - Hold every folder of it up to the root of the letter, without `FILE_SHARE_DELETE`. If the
     volume is mounted in a folder, these are also that folder and those around it, on the other
     volume. Each must be a real folder, but for the one where the volume is mounted: this is a
     reparse point like a junction, told from one by `GetVolumeNameForVolumeMountPointW`. Hold that
     one sharing only reading: if writing is shared, `mountvol` can still unmount the volume. This
     does not stop who opens it only to write its attributes, nor who gives the letter to another
     volume. So the place is what the card says, and **from step 6 on nothing goes by a path with a
     letter**, or with the folder where the volume is mounted.
   - **Ask the grip again, and open the place by its path**: it must be the same place, and the path
     must lead to the item, by volume and file number. The volume is compared by its name
     (`\\?\Volume{guid}\`): a copy of a disk has the same serial number, and on exFAT files of two
     volumes can have the same number and dates (`ours::mounted::the_same_file_of_another_volume_is_not_it`).
     Otherwise let go of the folders and start this step over, a few times, then `NoBin::Unknown`.

   Both checks are needed. Asking again notices a volume that got its letter back. It does not
   always notice that a folder around the one where the volume is mounted was exchanged for another:
   Windows may go on telling the old place for a while, mostly 100 ms after a folder was renamed,
   but once for more than two minutes, and then only opening it shows that something else is there. Later, or at once, it
   told the new place, or for a moment none. When differs between machines, so such an item is
   either refused or moved with the new place in its card. On the volume of the item itself no
   folder around it can be renamed once the item is held.

   The path that led to the item may stop working: reached through a `subst` letter, the item comes
   back to where it was also when the letter is gone (`other_ways_to_the_disk`). On a volume mounted
   nowhere there is no such path: `NoBin::Unknown`.
5. **The Bin is on**, by the policies and the two values, read now. Those of the user come from
   `HKEY_USERS\<SID>`, with the SID that names the folder of step 6, and never from
   `HKEY_CURRENT_USER`: this stays for the whole process that of whoever needed it first, maybe of a
   thread that acted for somebody else (`ours::refused::the_settings_are_of_whoever_owns_the_bin`).
   If they cannot be opened there, `NoBin::Unknown`, and not what Windows does without any.
   `MaxCapacity` 0 is off, also for
   an empty file, which would otherwise fit (`what_is_lost`). Otherwise `NoBin::Disabled`. This
   comes before the next step, as `SHQueryRecycleBinW` makes the Bin also on a disk where it is off,
   and writes the values of the volume that are missing (`all_the_steps_in_order`).
6. **Both folders of the Bin are real folders, and held**: `$RECYCLE.BIN` in the root of the volume
   and, but for exFAT, the one of the user in it. Open the first by the name of the volume
   (`\\?\Volume{guid}\$RECYCLE.BIN`, from the grip with `VOLUME_NAME_GUID`) and the second by its
   name in the first, which is open (`NtCreateFile` with `RootDirectory`). Open each itself
   (`FILE_FLAG_OPEN_REPARSE_POINT`), without `FILE_SHARE_DELETE`, see that it is a folder and no
   reparse point, and keep it open until the end. Through a junction the item would end in another
   folder, where nobody finds it. This comes **before any call to the Shell**, which on exFAT does
   not return when a file is there (`something_in_the_place_of_the_bin`). Only if one is missing,
   let `SHQueryRecycleBinW` make it, asked with the name of the volume too (`\\?\Volume{guid}\`,
   with the last backslash), then open both again as before, with the first ones still held. The
   grip of the item and of the folders does not stop Windows from making it. Otherwise
   `NoBin::Unknown`.

   **One call is not always enough**, on Windows Server 2022 and 2025 as on Windows 11. In the first
   half second after a volume was mounted in a folder and lost its letter, the call often answers
   success and has made `$RECYCLE.BIN`, but not the folder of the user in it. It counts how long the
   volume has been mounted there, not how many calls are made. Measured on NTFS and ReFS, 15 rounds
   on each disk:

   | Calls | The folder of the user is there |
   |---|---|
   | right after mounting, without a pause | often not after 25 calls, in about 130 ms |
   | right after mounting, 100 ms between them | after 433 ms at most |
   | right after mounting, 1 s between them | at the second call at the latest |
   | 2 s after mounting | at the first, 90 times of 90 |
   | on a volume that stays mounted | at the first, 90 times of 90 |

   It was never seen on a volume with a letter, nor on exFAT. Mounting and losing the letter were not
   tried apart.

   So, only while the call answers success and only the folder of the user is missing, wait 100 ms
   and ask again, then 300 ms and once more, then 1 s and a last time. After each call look at
   everything again as after the first, with what is there still held. If it is still missing:
   `NoBin::Unknown`, the item stays, and a second try works
   (`ours::mounted::right_after_mounting_it_is_whole_or_refused`).

   The last wait came later: on ReFS with Windows 11 on ARM the Bin was still half made after three
   calls, though the volume had been mounted for 2 s and Windows told the right path of the item. So
   the 90 of 90 above are no promise. It was seen only with a volume mounted just before
   (`ours::made::the_bin_is_made_every_time`). **Never make a folder of the Bin ourselves.** Look at the
   folders again also after each wait: Windows would follow one that became a junction.

   **The call may never return**: on exFAT it did not with a file in the place of the Bin, when it
   was asked with the letter. So it runs in a thread of its own and has 60 s. Then the answer is
   `NoBin::Unknown`, the thread is left to itself, as nothing can end it, and that volume is not
   asked again by the platform that asked. Whoever scans it anew has another platform, which asks
   once more: at worst 60 s for each scan, which is accepted. By the lock of step 8 only one at a
   time in the whole process waits for an answer, and whoever waited for that one looks at the
   folders afresh (`ours::made::who_waited_for_the_bin_looks_afresh`). The lock does not hold back a
   thread that Windows never answered: it may still be in its call while another scan asks.

   Asked as here, with the name of the volume and with the error windows of the thread turned off
   (`SetThreadErrorMode`), it returned at once also when a file came there right before the call
   (`ours::made::a_file_in_place_of_the_bin_is_seen`). Which of the two makes the difference was not
   tried.

   The thread that was left alone may still make the folders of the Bin later, when nobody holds
   what is there any more, and also through a junction that was put there meanwhile. That is
   accepted: it makes only empty folders with their `desktop.ini`, and only this user or an
   administrator can have put the junction. Holding the folders for a thread that may never end
   would keep the volume from being ejected.

   **Share writing** (`the_folders_of_the_bin_stay`). Moving something into a folder is writing to
   it: held sharing only reading, our own move fails with `ERROR_SHARING_VIOLATION`, by whatever
   name, and until the end nothing else goes to the Bin, by Explorer or by others. Nor would it
   help. An empty folder can become a junction where it is, on NTFS and ReFS, also by who opens it
   only to write its attributes, and no way of sharing stops that. What stops it is something in the
   folder: the outer one has that of the user in it, and that one the card of step 9. exFAT knows no
   junctions.
7. **The access list of the folder of the user is exactly the one above**, on NTFS and ReFS: the
   same three entries, in any order, whoever owns the folder. With another list, Windows neither
   shows nor restores what is in it (`a_bin_of_our_own`). Read it from the handle of step 6
   (`GetKernelObjectSecurity`). Otherwise `NoBin::Unknown`.
8. **There is room, and nothing of the item is only in the cloud.** One step, in this order:
   - *The room taken in the Bin*: the sum of the sizes in the cards whose content is there. List the
     held folder, take the names that start with `$I` or `$i`, and open each card by its name in it.
     **A card and its content belong together whatever the case of their names**, `$Ixxxxxx.bin` and
     `$Rxxxxxx.BIN` too: Windows lists such an entry. So do not compare the names, but open the one
     with `$R` in the held folder with `OBJ_CASE_INSENSITIVE`, only for its attributes: the disk
     itself knows which letters are the same. Only if it is not found the card has no content, and
     counts nothing: restoring leaves such cards. With any other answer it has one.

     What a card says may be remembered for the next item, or thousands of items would each read
     thousands of cards. Read it through one handle that keeps writers out, and remember it only if
     that handle tells the id, size and dates that the listing has. If somebody has it open for
     writing, read it all the same and do not remember it. It counts again only while the listing,
     made anew for each item, still has the same.

     Version 1 counts like version 2: Windows itself lists and restores it, and a Bin in use since
     before Windows 10 may hold some. A card must be sound: in version 2 the length it says is that
     of the rest of the card, and its path has its null at the end and nowhere before; in version 1
     it has 544 bytes, and a null somewhere in the 520 for the path, whatever follows. A card with
     its content that is not, is of another version or cannot be read makes the sum unknown:
     `NoBin::Unknown`, never skipped (`cards_of_other_kinds`, `all_the_steps_in_order`), and also
     for an item that would be too large for an empty Bin.

     The size of the volume, for a capacity that is not set, is asked by the name of the volume
     (`GetDiskFreeSpaceExW`).
   - *The item, in one pass*, for its size and for what is only in the cloud, right before the card,
     as **what is inside a folder cannot be held**. A file is asked through the grip. A folder is
     walked **from the grip, never by its path**: open the grip again for listing, and each folder
     in it by its name in the one that is open (`NtCreateFile` with `RootDirectory`). A link or a
     junction counts as itself, with no size, and is never entered. Whatever is only in the cloud
     ends the pass: `NoBin::CloudOnly`. Taken out of its folder, such a file may be deleted from the
     cloud as well, while the Bin holds a name without content. Tried only with the attribute
     `FILE_ATTRIBUTE_OFFLINE`: the machines have no cloud folder, and exFAT does not keep the
     attribute. Ask the listing before the entry is opened, which may not be allowed, and then the
     open entry too, as either may know first. Close
     all that was opened for the pass, or a folder does not move.
   - **Only one item at a time** in the whole process, by one lock from before step 1 to the end of
     the move. Otherwise two that each fit would take the same room
     (`ours::meanwhile::two_at_once_do_not_share_the_same_room`), and whoever waits while Windows
     makes the Bin would go by what was there before. So whoever has to wait has only asked whether
     its thread acts for another user, and does not hold the item yet. If Windows was asked for the
     Bin, the settings of step 5 are read again after that.

     This holds across volumes too, so a disk that hangs while a card is written stops the moves on
     all the others until it answers, and a Shell that does not answer stops them for its 60 s. That
     is accepted, and so is that nothing limits how long one waits in all: an operation holds the
     lock of the journal from its start to its end, so a second one would wait or be refused anyway.
     Between processes of the same user that lock does it.
   - If both together, with a margin, are more than the capacity, `NoBin::Full`.
9. **The card is a new file in the held folder**, of version 2, with the real place of step 4, as
   people know it, and the size of step 8. First **the name of the content must be free**: open it
   as in step 8, and go on only if it is not found. Otherwise the card would tell of a content that
   is not ours; if it is taken, take another name. "Access denied" may be a name that is on its way
   out, so another one is tried too, but if no name does, the answer says that error.

   Then make the card with `NtCreateFile`, exactly as it was tried:
   - `RootDirectory` is the held folder, `ObjectName` the name alone, `Attributes` is
     `OBJ_CASE_INSENSITIVE`;
   - disposition `FILE_CREATE`; options `FILE_NON_DIRECTORY_FILE`, `FILE_OPEN_REPARSE_POINT` and
     `FILE_SYNCHRONOUS_IO_NONALERT`; attribute `FILE_ATTRIBUTE_NORMAL`;
   - the access of the table below, sharing only reading.

   If it cannot be written, take it back as in step 10 and end there: nothing was asked to move.
   Otherwise flush it, and **keep it open until the item is in**: as long as it is there, the folder
   cannot become a junction. If it became one just before, the card is refused
   (`ERROR_CANT_RESOLVE_FILENAME`, on one ReFS `ERROR_BAD_PATHNAME`), and nothing goes where the
   junction leads (`the_folders_of_the_bin_stay`).

   Its name is six random letters or digits and the extension of the item. An extension longer than
   100 characters is left out, or the name in the Bin would be too long; Windows restores the item
   with its whole name all the same (`moved_by_handle`). If the name is taken, take another one.
   Overwriting would leave the older entry without its card: its content would be neither shown, nor
   restored, nor removed by emptying the Bin (`names_that_are_taken`, `an_entry_of_our_own`).
10. **The move is `NtSetInformationFile` with `FileRenameInformation`** on the grip of step 3, with
    `RootDirectory` the held folder, the new name alone, and `ReplaceIfExists` false. It works on
    NTFS, ReFS and exFAT. Nothing inside a folder may be open, not even by us, or it does not move
    (`with_things_held`).

    **If the move answers that the name is taken, nothing was moved**: take the card back at once,
    without asking the item where it is, which could take long, and start again from 9 with another
    name. Left there, it would tell of the content of somebody else.

    **With any other error, ask the item where it is before anything else.** A driver
    on the way can report an error for what the disk has done, and without its card the item would
    be lost in the Bin. If it is in the held folder under our name, the move is done: the card
    stays, and the answer is success. If it does not say, or is in a third place, the card stays
    too, and the answer is `RecycleError::Failed` with `Failure::Other`, which says that it is not
    known where the item is, and the name it may have in the Bin. Never seen: the test makes the
    move answer with an error (`ours::meanwhile::a_failed_move_leaves_all_as_it_was`).

    **If the item is where it was, take the card back through its own handle**, never by its path
    (`a_card_is_taken_back`). Another content may have come under the name since step 9, and the
    card must not tell of it:
    - Write zeros over the whole card and flush it: Windows does not see such a card. No way of
      marking or mapping it keeps us from that, as the handle is there. Should it fail all the same,
      go on.
    - Remove it with `FileDispositionInfoEx` and the flags to delete, with the semantics of POSIX,
      ignoring that it is read-only: sharing does not keep others from making it so. If that fails,
      as always on exFAT, lift the attribute through the handle (`FileBasicInfo`) and use
      `FileDispositionInfo`.

    Once the card is gone: if the name of the content was taken, start again from 9 with another
    name, otherwise answer with the failure of the move. **If the card still cannot be removed**, as
    on exFAT, and on Windows Server 2022 also on NTFS, while somebody has it mapped into memory, do
    not try again: the item is where it was, and the answer is `RecycleError::Failed` with
    `Failure::Other`, which says that a card stays, where, and whether it is blank. Beside a content
    it makes the next moves answer `NoBin::Unknown` (step 8) until somebody removes it.

    The card is taken back in the same way if the thread ends by a fault before the move was asked
    for, whatever the item says of its place: it cannot be in the Bin. After that, only if the item
    is where it was.

    **A folder that Windows refuses to move** (access denied) is answered with `Failure::InUse`:
    the rights came with the grip, so by far the likely reason is something open in it. For a file
    it is `Failure::Denied`.

    **An entry can be found again for certain only where ids last.** On exFAT the number of a file is
    the place of its entry, and dates and size can be given to any other one. There the item goes to
    the Bin, but without a receipt: it can be restored, and to free its room the person empties the
    Bin.

    So a letter that comes to stand for another volume between the card and the move changes
    nothing: the item goes to the Bin of its own volume, or the card is taken back there, and what
    the other volume has under the same names stays (`a_letter_changes_hands`).

    The other ways that were tried (`the_folders_of_the_bin_stay`, `moved_by_handle`):
    - `SetFileInformationByHandle` with `FileRenameInfo` and `RootDirectory` works nowhere:
      `ERROR_INVALID_PARAMETER`, on exFAT `ERROR_INVALID_NAME`.
    - With the full path by the name of the volume (`\\?\Volume{guid}\$RECYCLE.BIN\...`) it works
      everywhere, but goes by names again.
    - With the full path by the letter it works everywhere, and goes to whatever has the letter.
    - `FileRenameInfoEx` is refused by exFAT.

**The access each handle needs.** `CreateFileW` adds `FILE_READ_ATTRIBUTES` and `SYNCHRONIZE` to
what is asked, `NtCreateFile` does not.

| Handle | Access | Shares |
|---|---|---|
| the item (step 3) | `DELETE`, `FILE_READ_ATTRIBUTES`, `SYNCHRONIZE` | reading |
| the folders around it (step 4) | `FILE_LIST_DIRECTORY`, `FILE_READ_ATTRIBUTES`, `SYNCHRONIZE` | reading, writing |
| the folder where the volume is mounted (step 4) | the same | reading |
| the folders of the Bin (step 6) | the same, and `READ_CONTROL` to read the access list of step 7 from the handle | reading, writing |
| a card that is read (step 8) | `FILE_READ_DATA`, `FILE_READ_ATTRIBUTES`, `SYNCHRONIZE` | reading, deleting; everything if somebody has it open for writing |
| the item once more, if a folder, and the folders in it (step 8) | `FILE_LIST_DIRECTORY`, `SYNCHRONIZE` | everything: the grip has `DELETE` |
| the content of a card, and whether a name is free (steps 8 and 9) | `FILE_READ_ATTRIBUTES`, `SYNCHRONIZE` | everything |
| our card (step 9) | `FILE_WRITE_DATA`, `DELETE`, `FILE_READ_ATTRIBUTES`, `FILE_WRITE_ATTRIBUTES`, `SYNCHRONIZE` | reading |

A folder open only for its attributes can be renamed all the same (`with_things_held`).

**What can still happen**, as it cannot be held:

- The letter of the volume or the folder where it is mounted changes after step 4. The item goes to
  the right Bin, but its card says the place as it was: Windows would restore it to whatever that
  path leads to.
- Something is added to a folder, or grows in it, after the count of step 8. It goes to the Bin with
  the rest and comes back with it, but the card says the size that was counted.
- A file in a folder becomes one that is only in the cloud, or such a file is added, after that
  count. It goes to the Bin too.
- A file in a folder is opened by somebody. Then the move fails and nothing moves.
- Something else goes to the Bin after its cards were read, or somebody lowers the capacity after it
  was read. Like a folder that grows by more than the margin, this may leave the Bin beyond its
  capacity, and Windows may drop this entry or older ones whenever it likes.
- A card that is remembered changes without its folder telling: written to by another name of the
  file, or by a program that still has it open, until that closes it. The room is then counted with
  what it said before. Only the user, administrators and SYSTEM can do it. Opening every card for
  this would take 190 ms for 10,000 of them, listing them takes 25 ms and reading them all 380 ms.
- **On exFAT all users share one Bin**, but each has a capacity of their own, and nobody can read
  that of another. An entry that fits for one user may be beyond the capacity of another, and the
  next time that one deletes something Windows may drop older entries. The same happens when anybody
  deletes there with Explorer.
- Another program, or this one started by another user, puts something in the Bin between the count
  and the move: the lock of step 8 is only for this program and this user.
- Another content comes under the name of ours between the look at it and the move. The move fails,
  but until the card is blank, a moment later, it tells of that content. If the process ends in that
  moment, it stays so.
- An administrator or a policy turns the Bin off after step 5, or changes the access list of the
  folder after step 7. The move itself deletes nothing, but with another access list Windows neither
  shows nor restores the entry.

## Not tried

- **Windows 10** with these tests, and Windows 11 on x64. By hand, on Windows 10 Pro 22H2 (19045)
  and a local NTFS system drive, `gigasift` moved made-up files and folders to the Bin, one file was
  restored from there, and one was deleted for good from it. This says nothing about the cases above
  in which something is refused or can be lost.
- A user who is no administrator at all: only the administrator without the rights was. An
  administrator other than the owner of the session, and a user whose session is not the one
  Explorer runs in.
- Removable and network drives (only a share of the same machine), encrypted volumes, FAT32.
- Files that are only in the cloud, or in a folder that a cloud program looks after.
- Known folders, such as Documents, moved to another disk: Windows may keep other settings for them.
- Storage Sense, Disk Cleanup, and what happens at the next sign-in: any of them may clear the Bin.
  Disk Cleanup was started and changed nothing, but there was no proof that it had really run.
- Whether open windows of Explorer and the icon of the Bin notice an entry of ours by themselves.
- A loss of power during the move.

## Decision

**Items go to the Bin by a move of the opened handle, with a card of ours, under the conditions
above.** `IFileOperation` is not used, not even as a fallback.

- `IFileOperation` answers questions 1, 3 and 6 as we need and keeps to the format of Windows by
  itself. It fails question 2: one case, but a loss for good that nothing announces, and our own
  check of the size cannot close it, because the process may use a capacity it read earlier.
- With the move by handle no way was found to lose anything, and the item moved is the one that was
  opened and checked.
- An item that does not fit when it is counted is refused, not moved beyond the capacity: Windows
  may drop such an entry, and older ones with it, whenever it likes. What changes between the count
  and the move, as listed above, can still end there.
- The price is a format that Microsoft does not document. Whatever differs from what is described
  here (version of the card, access of the folder, kind of volume) is refused with `NoBin::Unknown`,
  and the tests are repeated on new versions of Windows.
- Windows 10 and a user without administrator rights are tried by hand, on a folder made for it,
  before the first release that moves anything. For Windows 10 a first trial was made (see above);
  no trial is known to have been made without administrator rights.
