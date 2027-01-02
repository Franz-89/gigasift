# JSON output

With `--json`, `volumes`, `scan`, `suggest`, `duplicates`, `delete`, `zip` and `log` print their
result as one JSON object.

- Standard output has the object and nothing else. Lists, questions, warnings and progress go to
  standard error.
- The exit code goes with the object: see the [exit codes](command-line.md#exit-codes). Read it first.
- There is no object if the command line was wrong (exit 2), if `scan`, `duplicates`, `suggest` or
  `log` could not give a result, or if one of the first three was stopped. The reason is on
  standard error.
- `delete`, `zip` and `duplicates --delete` print the object at the end, also with exit 1, 3 or 4.
  If standard output cannot take it after something was done, it goes to standard error. `duplicates --delete` has none
  if its search failed or was stopped.

## Stability

Every object has `format`, the version of this shape, now `1`, and `command`, the name of the
command. The names listed below (outcomes, reasons, rules and so on) are meant for programs and
are not meant to change. The sentences in `detail`, `why`, `what_happens` and `short_of_space` are
for people and can change at any time: do not parse them. There is no released version of Gigasift
yet, so the shape is not frozen. New fields and new names can appear: ignore what you do not know.
The order of the fields means nothing.

## Values in general

- Sizes are whole numbers of bytes. They can be larger than 2^53.
- Times in `log` are seconds since 1970, UTC. Times in `scan` are durations in seconds.
- One name means one thing: `size` is what something takes on disk, `logical` is the size of the
  content.
- Paths are as they are on disk, not escaped beyond what JSON needs. Half of a surrogate pair,
  which a Windows name can have, is written as `<U+D800>` and the like.
- A path that the Windows Gigasift runs on would read as another one has `\\?\` in front
  (`\\?\UNC\` on a share): one with a name that ends in a dot or a space, or with the name of a
  device, such as `NUL` or, in some versions, `CON`. `scan`, `suggest` and `duplicates` take it back
  as it is; `delete` and `zip` take it as that name, and remove or zip nothing by a name that ends
  in a dot or a space.

## volumes

`volumes`: a list, one object for each drive.

| Field | Type | Meaning |
|---|---|---|
| `root` | string | Such as `C:\`. |
| `label` | string | Can be empty. |
| `file_system` | string | As Windows names it, such as `NTFS`. |
| `volume_id` | string | 16 hexadecimal digits. |
| `total`, `free` | number | Bytes. |
| `kind` | string | `fixed`, `removable`, `network` or `other`. |
| `rotational` | boolean or null | Null if it is not known. |

A drive that cannot be read is left out and named on standard error.

```json
{
  "format": 1,
  "command": "volumes",
  "volumes": [
    { "root": "C:\\", "label": "System", "file_system": "NTFS", "volume_id": "00000000deadbeef",
      "total": 500000000000, "free": 120000000000, "kind": "fixed", "rotational": false }
  ]
}
```

## scan

| Field | Type | Meaning |
|---|---|---|
| `method` | string | `file_index` or `walk` (folder by folder). |
| `full_scan_reason` | string or null | Why everything was read again. Null if a saved scan was brought up to date. |
| `scan_seconds`, `total_seconds` | number | |
| `files`, `dirs` | number | |
| `logical` | number | The sizes of the files. |
| `allocated` | number | What they take on disk. |
| `volume_used` | number or null | Null unless a whole drive was scanned. |
| `unattributed` | number or null | `volume_used` minus `allocated`; negative if more was counted than the drive uses. Null as above. |
| `unreadable` | number | What could not be read. |
| `entries`, `tree_bytes`, `peak_memory` | number | Entries in memory, the memory they take, and the most the program used. |
| `top` | list | The largest entries: `path` and `allocated`. `--top` sets how many. |
| `stage_seconds` | object | `load`, `refresh` and `scan`: a number, or null for a stage that did not happen. |

`full_scan_reason` is one of `no_snapshot`, `snapshot_unusable`, `volume_changed`,
`history_lost`, `too_many_changes`, `requested` (`--full`) or `not_supported`.

```json
{
  "format": 1, "command": "scan", "method": "walk", "full_scan_reason": "not_supported",
  "files": 10, "dirs": 6, "logical": 19595401, "allocated": 19599440,
  "volume_used": null, "unattributed": null, "unreadable": 0,
  "top": [ { "path": "D:\\demo\\backup", "allocated": 9113600 } ],
  "stage_seconds": { "load": null, "refresh": null, "scan": 0.0024845 }
}
```

## suggest

| Field | Type | Meaning |
|---|---|---|
| `suggestions` | list | See below. |
| `sums` | object | `safe` and `review`: the bytes of the suggestions of that level. |
| `not_estimated` | number | Folders for which there was no time to estimate a zip, or to finish estimating it. |
| `compress` | list | The folders of programs worth compressing where they are, the largest first. They are in no sum. See below. |
| `compress_not_estimated` | number | Folders of programs for which there was no time to estimate that. |
| `unreadable` | number | What the scan could not read. |
| `cloud_drive` | boolean | The drive is a cloud drive: nothing is suggested there. |
| `whole_volume` | boolean | A whole volume was looked at. False for a folder: what lies outside it is not judged. |

Each suggestion:

| Field | Type | Meaning |
|---|---|---|
| `rule` | string | Which rule. |
| `level` | string | `safe`, `review` (for you to judge) or `info` (only explained). |
| `app` | string or null | The program or the kind of project it is about. |
| `action` | string | `recycle`, `zip`, `empty_bin`, `choose` or `explain`. |
| `bytes` | number | What it takes on disk, not counted by another suggestion. For a zip, what the zip is expected to save. |
| `why`, `what_happens` | string | Sentences. |
| `paths` | list of strings | All of them, the largest first. `--top` does not cut them. |
| `after` | list of strings | For a zip: remove these first. |
| `synced` | boolean | It is synced, so removing it removes it from the cloud too. Its level is never `safe`. |
| `days_still` | number or null | Days since the last change, where the rule looks at that. |
| `use_unchecked` | boolean | It could not be checked whether a program is using it. |

Each folder in `compress`:

| Field | Type | Meaning |
|---|---|---|
| `path` | string | The folder, to give to `compress`. |
| `files` | number | How many of its files can be compressed. |
| `bytes`, `expected` | number | What those files take on disk now, and what they are expected to take. |
| `saving` | number | The difference. |

The rules are `temp_files`, `browser_cache`, `thumbnails`, `graphics_cache`, `crash_reports`,
`app_cache`, `installers`, `old_downloads`, `phone_backup`, `recycle_bin`, `regenerable`,
`package_cache`, `still_folders`, `large_files`, `virtual_memory`, `hibernation`,
`previous_windows`, `windows_components`, `windows_updates` and `virtual_disk`.

```json
{
  "format": 1, "command": "suggest",
  "suggestions": [
    { "rule": "regenerable", "level": "safe", "app": "Node", "action": "recycle",
      "bytes": 5242880, "paths": [ "D:\\demo\\site\\node_modules" ], "after": [],
      "synced": false, "days_still": 348, "use_unchecked": false,
      "why": "folders that can be built again, ...", "what_happens": "goes to the Recycle Bin, ..." }
  ],
  "sums": { "safe": 5242880, "review": 0 },
  "not_estimated": 0, "compress": [], "compress_not_estimated": 0,
  "unreadable": 0, "cloud_drive": false, "whole_volume": false
}
```

## duplicates

Without `--delete`.

| Field | Type | Meaning |
|---|---|---|
| `groups` | list | Those that give back the most first; `--top` sets how many. |
| `recoverable` | number | What all groups would give back on disk, also those not listed. |
| `recoverable_at_most` | boolean | A file may have a name that the scan did not see, so less may come back. |
| `group_count` | number | All groups, also those not listed. |
| `unread` | number | Files that could not be read. |

Each group:

| Field | Type | Meaning |
|---|---|---|
| `kind` | string | `files` or `folders`. |
| `logical` | number | The size of the content of one copy. |
| `recoverable` | number | What the other copies take on disk, those whose deletion would give something back. |
| `digest` | string | 64 hexadecimal digits, the same for the same content. |
| `keep` | string | The path proposed to stay. |
| `reason` | string | Why that one. |
| `members` | list of strings | All the paths, `keep` first. |

`reason` is one of `in_kept_folder`, `several_names`, `outside_passing_folders`, `oldest` or
`shortest_path`.

```json
{
  "format": 1, "command": "duplicates",
  "groups": [
    { "kind": "files", "logical": 3145728, "recoverable": 3145728,
      "digest": "8ac7a2172c46720931b260727eda1a36c7015ac3bd4dc779996df0a458159ffb",
      "keep": "D:\\demo\\backup\\holiday.mp4", "reason": "shortest_path",
      "members": [ "D:\\demo\\backup\\holiday.mp4", "D:\\demo\\videos\\holiday.mp4" ] }
  ],
  "recoverable": 5242880, "recoverable_at_most": true, "group_count": 2, "unread": 0
}
```

## delete, zip and duplicates --delete

The three share one shape. `command` is `delete`, `zip` or `duplicates`.

| Field | Type | Meaning |
|---|---|---|
| `dry_run`, `permanently` | boolean | The options given. |
| `items` | list | What would be moved, was moved or was to be. See below. |
| `included` | list | Paths inside an item, which go with it: `path` and `inside`. |
| `shared` | list | Space that items share, free only once all are gone for good: `size` and `items` (paths). |
| `refused` | list | What nothing is done to: `path`, `reason` and `detail`. |
| `missing` | list of strings | Paths with nothing there. |
| `sums` | object | See below. |
| `stopped` | string or null | Why it did not go through. |
| `short_of_space` | list of strings | Only `zip`: a sentence for each drive with too little room. |

`sums`: `to_bin`, what the list would move to the Recycle Bin; `in_bin`, what is there from this
command; `freed`, what was deleted for good (numbers); `in_bin_at_most` and `freed_at_most`
(booleans), true where the number is the most it can be.

`stopped` is `cancelled`, `not_confirmed` (not all that needed a `yes` had one, or `--yes` did not
go on), `not_asked` (a question could not be asked: there is no terminal, or writing it failed),
`list_not_shown`, `log_failed` (the log may be incomplete) or `last_not_logged` (the last item
acted on is not in it). It is never null where the command exits with 4. After a list or a question
that did not reach anyone, what it was about stays where it is.

Each of `items`:

| Field | Type | Meaning |
|---|---|---|
| `path` | string | |
| `action` | string or null | `recycle`, `zip`, `delete_from_bin` (from the Recycle Bin) or `delete_for_good`. Null for an entry that was not in the list. |
| `size` | number | What it takes on disk. |
| `files` | number or null | Null for a link. |
| `warnings` | list of strings | `in_synced`, `holds_synced`, `cloud_only`. |
| `outcome` | string or null | Null if nothing was to be done: a dry run, or no `yes`. |
| `reason` | string or null | See below. |
| `detail` | string or null | A sentence, where something was not done. |
| `zip_to` | string or null | Only `zip`: where the zip goes. |
| `expected_size` | number or null | Only `zip`: its expected size; null if it cannot be told. |
| `archive`, `archive_size` | string and number, or null | Only `zip`: the zip that was written, and its size. It can be there also if the folder stayed. |

Where `archive` is there and the folder stayed, the zip was checked against the folder, and only
the Recycle Bin said no, if and only if `reason` is one of `bin_off`, `too_large`, `bin_full`,
`path_too_long`, `no_bin`, `cloud_only` or `bin_unsure`. With any other reason do not remove the
folder on the strength of the zip: it may not hold all of it, or its check did not end.

`outcome` is one of:

| Value | Meaning |
|---|---|
| `in_bin` | In the Recycle Bin. |
| `deleted` | Deleted for good. |
| `partly_deleted` | Only part of it was deleted. |
| `set_aside` | The Recycle Bin did not take it; it is where it was. |
| `skipped` | Left alone. |
| `failed` | Windows gave an error: check whether it is still there. |
| `not_reached` | The command stopped before its turn. |
| `not_begun` | The operation did nothing at all. |

`reason` is null for `deleted`, `partly_deleted`, `not_reached`, and for an `in_bin` that simply
worked. An item that stays in the Recycle Bin after an attempt to delete it has `outcome` `in_bin`
and a `reason`: one of those for `skipped`, or the words `skipped` or `not_reached`. With
`permanently`, on a disk where nothing can be found again in the Recycle Bin, such as exFAT, no
deletion is tried: the item is `in_bin` with `action` `delete_from_bin` and `reason`
`not_found_in_bin`, and the log has only its move.

### Reasons with set_aside, and with skipped for zip

`bin_off`, `too_large`, `bin_full`, `path_too_long`, `no_bin` (the drive has no Recycle Bin),
`cloud_only`, `bin_unsure`.

### Reasons with failed

`missing`, `in_use`, `access_denied`, `system_error`.

### Reasons with skipped

- On the disk or in the Recycle Bin: `missing`, `replaced`, `changed`, `new_content`,
  `content_changed`, `ambiguous`, `unreadable`, `not_cleared`, `check_failed`, `cancelled`,
  `not_found_in_bin`.
- From the checks of copies and zips before a move: `no_copy_stays`, `copy_gone`,
  `copy_unchecked`, `copy_differs`, `kept_copy_differs`, `group_mismatch`, `folder_unopened`,
  `zip_unverifiable`, `zip_failed`, `program_error`, `zip_unprotected`, `unfinished_zip_left`,
  `zip_left`.
- Before a deletion from the Recycle Bin: `nothing_stands_for_it`, `zip_altered`, `copy_altered`.
- At the second look, before deleting for good: any reason of `refused` below, `not_found`,
  `changed`, or `last_copy` (`duplicates --delete`: the copy that was to stay changed).

### Reasons with not_begun

`other_scan`, `other_search`, `other_disk`, `now_protected`, `new_warning`, `operation_running`,
`log_unavailable`, `root_unreadable`, `places_unknown`, `place_unreadable`, `scan_outdated`,
`scan_failed`, `unsupported_place`, `system_error`.

### Reasons in refused

- It may not be removed: `not_in_scan`, `scanned_root`, `no_position`, `protected`,
  `holds_protected`, `listed_twice`, `conflict`.
- It cannot be opened by its name: `unopenable_name` (it, or a folder around it, has a name that
  ends in a dot or a space, for instance). Gigasift removes and zips nothing by such a name.
- The path cannot be chosen: `null_character`, `device`, `ends_in_dot_or_space` (nor is anything
  removed or zipped by the name written in full), `volume_root`, `mounted_volume`, `not_a_folder`, `link_to_server`, `link_off_share`, `unreadable`, `unsure`, `changed`,
  `no_mount`, `unknown_volume`, `system_error`. (`wildcard` ends the command with exit 2, and
  `missing` paths are listed in `missing`.)
- Its disk or folder could not be looked at: `cancelled`, `scan_failed`, `root_unreadable`,
  `places_unknown`, `place_unreadable`, `scan_outdated`, `unsupported_place`.
- `zip` only: `zip_needs_folder`, `zip_link`, `zip_several_names`, `zip_cloud_only`, `cannot_zip`
  (it holds something a zip cannot keep), `zip_exists`, `zip_network_volume` (no zip is made on a
  network drive), `zip_no_change_time` (nor on a disk that keeps no time of the last change, such
  as exFAT).
- `duplicates --delete` only: `last_copy`, or a reason of `not_begun`.

```json
{
  "format": 1, "command": "zip", "dry_run": true, "permanently": false,
  "items": [
    { "path": "D:\\demo\\backup", "action": "zip", "size": 9113600, "files": 5, "warnings": [],
      "outcome": null, "reason": null, "detail": null,
      "zip_to": "D:\\demo\\backup.zip", "expected_size": 6529614,
      "archive": null, "archive_size": null }
  ],
  "included": [], "shared": [],
  "refused": [
    { "path": "D:\\demo\\videos\\clip.mp4", "reason": "zip_needs_folder",
      "detail": "only a folder can be zipped" }
  ],
  "missing": [],
  "sums": { "to_bin": 9113600, "in_bin": 0, "in_bin_at_most": false,
            "freed": 0, "freed_at_most": false },
  "stopped": null, "short_of_space": []
}
```

## programs

| Field | Type | Meaning |
|---|---|---|
| `programs` | list | The largest first, those of unknown size last; `--top` sets how many (default 20). |
| `total` | number | How many there are in all. |
| `components_left_out` | number | Those that only `--components` lists. |

Each program:

| Field | Type | Meaning |
|---|---|---|
| `id` | string | Where Windows keeps it. It can change when the program is updated. |
| `name` | string | |
| `publisher`, `version` | string or null | |
| `kind` | string | `program`, `store_app`, or `component`: needed by other programs, told by its name. |
| `folder` | string or null | Its own folder, where it is known. |
| `bytes` | number or null | |
| `bytes_from` | string or null | `measured` on the disk, or `declared` by the program and often wrong. Null with `bytes`. |
| `installed` | number or null | For a Store app, when it was last updated. Many others write that too. |
| `last_used` | number or null | Null if Windows keeps no trace, which does not mean that it was never used. |
| `little_used` | boolean | At least 500 MiB and last used 90 days ago or more. |
| `removal` | string | `own_uninstaller`, `windows`, or `windows_settings`: only from there, as how to start its uninstaller is not clear. |

```json
{
  "format": 1, "command": "programs", "total": 1, "components_left_out": 4,
  "programs": [
    { "id": "machine64\\Kite", "name": "Kite", "publisher": "Kite Works", "version": "2.1",
      "kind": "program", "folder": "D:\\Programs\\Kite", "bytes": 3221225472,
      "bytes_from": "measured", "installed": 1764547200, "last_used": 1781481600,
      "little_used": true, "removal": "own_uninstaller" }
  ]
}
```

## compress and decompress

The two share one shape. `command` is `compress` or `decompress`. Sizes are what files take on the
disk.

| Field | Type | Meaning |
|---|---|---|
| `dry_run` | boolean | The option given. |
| `items` | list | The files and folders that were chosen and are allowed. See below. |
| `refused` | list | What nothing is done to: `path`, `reason` and `detail`. |
| `missing` | list of strings | Paths with nothing there. |
| `before`, `after` | number | What the files gone through took, and take now. Both 0 where nothing was done. |
| `stopped` | string or null | `cancelled`, `not_confirmed`, `not_asked`, `list_not_shown`, `log_failed`, `last_not_logged`, or `no_room`: bringing files back stops before the disk is full. |

Each of `items`:

| Field | Type | Meaning |
|---|---|---|
| `path` | string | |
| `files` | number | How many files could be changed. |
| `before` | number | What these files take, or took. |
| `expected` | number | What they would take; for `compress` an estimate. |
| `after` | number or null | What they take now, read from the disk. Null if nothing was done. |
| `changed` | number or null | How many were changed. |
| `not_reached` | number or null | How many the command stopped before. |
| `left` | object | How many files are left as they are, by reason: see below. |
| `reason`, `detail` | string or null | Why the work did not begin, if so: `reason` is one of the protected places or errors above. |

In `left`, `small`, `in_cloud`, `driver`, `already` (compressed in any way, or at full size),
`not_smaller` and `encrypted_or_sparse` are as they should be. `in_use`, `access_denied`,
`changed` (since the scan), `missing` and `system_error` are files that could not be done: with
them the command exits with 3, or with 1 if nothing was changed.

Further reasons in `refused`: `synced`, `link`, `not_ntfs`, and `no_room`, where the disk lacks
room to bring all back.

```json
{
  "format": 1, "command": "compress", "dry_run": false, "stopped": null,
  "before": 847249408, "after": 479199232, "refused": [], "missing": [],
  "items": [
    { "path": "D:\\demo\\app", "files": 2888, "changed": 2869, "not_reached": 0,
      "before": 847249408, "expected": 487081605, "after": 479199232,
      "left": { "small": 3286, "not_smaller": 19 }, "reason": null, "detail": null }
  ]
}
```

## log

| Field | Type | Meaning |
|---|---|---|
| `entries` | list | The newest first; `--top` sets how many (default 50). |
| `damaged` | number | Lines of the log that are damaged and left out. |

Each entry:

| Field | Type | Meaning |
|---|---|---|
| `action` | string | `recycle`, `zip`, `delete_for_good`, `delete_from_bin`, `uninstall`, `compress` or `decompress`. |
| `outcome` | string | `in_bin`, `deleted`, `partly_deleted`, `resized` (compressed or brought back), `set_aside`, `skipped`, `failed`, or `unfinished` (interrupted, or still going on). |
| `reason` | string or null | With `set_aside`: a reason of `set_aside` above. With `failed`: one of `failed`. With `skipped`: one of the first list for `skipped`, or `no_bin`. Else null. |
| `left` | number or null | With `partly_deleted`: how many items are still there, at least. |
| `before`, `after` | number or null | With `resized`: what the files took on the disk, and what they then took. |
| `detail` | string | A sentence. |
| `started` | number | |
| `ended` | number or null | Null while unfinished. |
| `logical` | number | The sizes of its files. |
| `path` | string | |

The log keeps less than the command says at the time: an item that `delete` or `zip` tells as
skipped with a reason from the checks of copies and zips is `check_failed` here, and one that the
Recycle Bin did not take for a zip is `no_bin`, without why.

```json
{
  "format": 1, "command": "log", "damaged": 0,
  "entries": [
    { "action": "zip", "outcome": "skipped", "reason": "changed", "left": null,
      "before": null, "after": null,
      "detail": "skipped: it was written to after the scan, scan again",
      "started": 1798553200, "ended": 1798553260, "logical": 2097152, "path": "D:\\demo\\photos" }
  ]
}
```

## Names that no command prints

These exist in the program for results that no `--json` output shows yet:

- kinds of protected place: `locked`, `contents_only`, `program`, `other_profile`, `own_data`,
  `synced`, `contents_only_in_protected`, `removable_in_protected`;
- problems with a group of duplicates: `keep_not_in_group`, `nothing_chosen`, `chosen_twice`,
  `keep_chosen`, `not_in_group`, `nested`, `keep_failed`, `extra_data`, `names_changed`;
- problems with a copy or a zip: `untellable`;
- what a zip cannot keep: `link`, `several_names`, `encrypted`, `extra_streams`, `not_unicode`,
  `ambiguous_name`, `special`, `name_too_long`;
- errors of a zip: `no_space`, `disk_full`, `zip_corrupt`, `io_error`.
