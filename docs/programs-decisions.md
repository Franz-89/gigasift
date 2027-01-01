# Installed programs: decisions and measures

Measured on one real PC on 2027-01-01, reading only. Counts, no names.

| What | Programs | Store apps | Components |
| --- | --- | --- | --- |
| Listed | 83 | 48 | 19 |
| With a folder of their own | 59 | 48 | 3 |
| That say their size | 48 | 0 | 15 |
| With a last use | 24 | 18 | 0 |
| Removed only from the settings of Windows | 4 | 0 | 0 |

The whole list takes about 0.9 s. Repeat it with
`cargo test -p gigasift-win --lib programs::tests::count -- --ignored --nocapture`.

- **Traces of use.** Four of them, and the latest counts: what the user started from the desktop
  and the Start menu (`UserAssist`, with the targets of the shortcuts), what ran in the last days
  (`bam`) and the names in `Prefetch`, the last two only for an administrator. A name in `Prefetch`
  counts only if one program alone has a file of that name.
- **A use before the day of installation is kept.** Many programs write there the day of their last
  update, so leaving it out would lose real uses.
- **Spelling of folders.** A folder is followed to where it really is, then spelled with the letter
  of its drive, as in a scan. Without that, neither the sizes nor the check on folders that are too
  general would find a match.
- **A folder that is not all text** is as if it were not known, like what the user ignores.
- **Components** are told by words in the name, as Windows keeps no mark of them. They are never
  suggested. A mistake only moves a program behind a filter.
- **The age of a Store app** is the day of its last update: Windows keeps no other.
- **Compared with Programs and Features of Windows:** the same programs, except three tools of
  Windows that are registered there without a plain name. They are parts of the system, so they stay
  out.
- **Uninstallers start through Explorer.** Tried from a process with the rights of an administrator:
  what Explorer starts has the normal ones (medium integrity, the group of administrators only to
  deny). If Explorer is not running nothing is started.
- **The end of an uninstaller is read from the registry.** Its process says nothing, as many go on
  from a copy of themselves. A program counts as gone after three seconds without its entry, so an
  update that writes it again is not taken for a removal.
- **The log is not held while waiting**, so other operations can be carried out meanwhile.
- **Made-up programs** are removed for real only on GitHub, in `virtual-disk.yml` with
  `only=programs`: for one user and for all, closed halfway, going on from a copy, and a Store app.
