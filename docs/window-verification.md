# Windows window verification

## Off-screen measurements

The page test sends 1,000 sequential requests for 64 rows out of 300,000 synthetic siblings. It
starts at the last page and steps back by 271 rows. Each sample starts before the viewport request
and ends when the worker's queued page is available through `WindowApp`. The cold page starts
with an already built tree and includes opening the scan, the first sort and delivery of the page.

The frame test uses the same scroll positions at 144 DPI with varied sizes, file counts and dates.
It warms up once, then times from the start of layout to the end of composition in a reused
1650 × 2565 off-screen bitmap, including `GdiFlush`. It also times the first frame after the Name
sort arrives.

Both tests then look at the suggestions and at the duplicates, and the frame test also at the
programs. The page test repeats the same
scrolling during each of the two searches, which read the whole tree without a pause on their own
thread, and checks that the search is still running at the end. The frame test moves through each
of these pages at 1650 × 1000, where each frame lays out again the text of the current row. That
of the duplicates has open groups and the picture of the current copy.

Last, the frame test draws a map of 705 tiles, about as many as a map can have, at 2560 × 1400. It
also times the answer to an arrow, from the key to the new current tile. Laying out a folder with
300,000 files is timed on its own, without drawing, with a target of 50 ms.

The page test checks 1,000 pages with 64 rows each, 64,000 formatted rows, zero extra wide orders
and zero disk-facing host calls during scrolling. It counts wide orders by the allocation of their
inverse positions. Debug builds and CI check the counters without timing.

Run the tests separately on a Windows developer PC. Set `GIGASIFT_MEASURE=1` to enforce the p95
targets of 8 ms per page and 16.7 ms per frame.

```powershell
$env:GIGASIFT_MEASURE = '1'
cargo test --release -p gigasift-ui --test scroll_scale -- --nocapture
cargo test --release -p gigasift-ui --lib model::fixture::scrolling_frame_time -- --ignored --exact --nocapture
cargo test --release -p gigasift-app --lib a_large_folder_is_laid_out_in_time -- --ignored --nocapture
Remove-Item Env:GIGASIFT_MEASURE
```

| Check | Desktop PC, Windows 10 x64 22H2 |
| --- | --- |
| Page p50 / p95 / p99 | 0.095 / 0.117 / 0.141 ms |
| The same while suggestions are looked for | 0.104 / 0.134 / 0.159 ms |
| The same while duplicates are looked for | 0.102 / 0.121 / 0.141 ms |
| Cold page | 80.4 ms |
| Frame p50 / p95 / p99 | 9.6 / 13.4 / 14.6 ms |
| First frame after sorting by Name | 8.4 ms |
| Suggestions frame p50 / p95 / p99 | 2.9 / 3.4 / 4.1 ms |
| Duplicates frame p50 / p95 / p99 | 2.9 / 4.0 / 4.7 ms |
| Programs frame p50 / p95 / p99 | 4.0 / 5.6 / 7.8 ms |
| Map frame p50 / p95 / p99 | 4.0 / 4.8 / 5.2 ms |
| Map, answer to an arrow p50 / p95 / p99 | 1.2 / 2.0 / 2.1 ms |
| Map, layout of 300,000 files p50 / p95 | 4.7 / 7.4 ms |

Measured on 2027-01-01, the map last. That day other runs on the same PC had peaks in the p95 of
pages that had not changed, up to 22 ms for the list and 11 ms for the map, with the same medians.
After compressing in place was added, the window was compared in turns with the version before it,
with another program rendering on the same PC: over five turns each, the p95 of the list was 17.0 to
19.0 ms and 16.5 to 19.2 before, and that of the suggestions 5.9 to 6.2 and 6.0 to 6.2. The figures
above, of a quiet PC, were not taken again.

The live window was observed at 343 MB after a scan of 2.6 million files and a search for duplicates.

The worker and WinHost check passed on GitHub on 2026-12-31. Repeat it with `virtual-disk.yml` and `only=scan`. The existing jobs run
it on 4 KiB NTFS with and without administrator rights, and on exFAT and ReFS using folder walks.

## Removal on a real Recycle Bin

The Bin jobs of `virtual-disk.yml` (`only=bin`) call the window's host as its worker does, on
virtual disks with NTFS, ReFS and exFAT. They never run on a developer's PC.

| Test | What it shows |
| --- | --- |
| `window_removal_moves_and_logs_the_reviewed_item` | One item goes to the Bin and to the journal |
| `window_frees_only_what_its_last_operation_moved` | Emptying asks first and leaves what an earlier operation moved |
| `window_flow_moves_zips_and_frees_only_its_receipts` | The original of a zip is freed, the zip and an earlier item stay |
| `window_deletes_for_good_only_what_the_bin_refused` | Nothing is deleted at the refusal, one item only after its own yes |
| `a_suggested_item_that_changed_or_is_open_stays` | Of three suggested folders only the untouched one goes to the Bin |

exFAT keeps neither lasting file ids nor the time of the last change. There the window offers no
emptying of the Bin and zips nothing, and the tests check that.

`fixture_exercises_the_whole_removal_flow_in_memory` goes through the same steps, a cancelled zip
and a failed refresh on the invented disks of the demo.

## Manual checks

Run the window with invented data using the command below. Add `-- --locale it` for Italian.
Paper Moons has 300,000 siblings and F5 adds `Fresh report.txt`. Weather Kites opens normally
and refuses F5, so you can check that the previous rows remain visible.

```sh
cargo run --release -p gigasift-ui --example window_fixture
```

Use `cargo run --release -p gigasift-ui` with a dedicated temporary sample folder for the Windows
prompt and shell actions. Use the fixture or that folder for the Windows 10 1809 visual check.

The user tried stage 1 on Windows 10 x64 on 2026-12-31. The report covers the whole trial, not
each line: one fault, shares of the parent folder that put small files first, now fixed, and
"everything else works". "Asked" marks what was on the list for that trial.

| Check | Result |
| --- | --- |
| Change drives during a slow scan and cancel a scan | Cancelling asked, no fault reported |
| F5 finds a new file, and a refused refresh keeps the previous rows | Refused refresh tried with invented data |
| Jump to the last row | Asked, no fault reported |
| Search, including visible control and direction escapes | Search asked, no fault reported. Escapes covered by tests only |
| Keyboard navigation and sorting | Sorting fault found and fixed, keyboard tried by the developer |
| Narrator | Optional in the trial, no result reported |
| High contrast | Not tried on the live window |
| Light theme | Asked, no fault reported |
| Dark theme | Asked, no fault reported |
| 150% scaling and moving between two monitors | 150% tried, two monitors asked if present |
| Accept the Windows administrator prompt | Asked, no fault reported |
| Refuse the Windows administrator prompt | Asked, no fault reported |
| Open in Explorer | Asked, no fault reported |
| Copy path | Asked, no fault reported |
| Choose a folder | Asked, no fault reported |

The user tried stages 2 to 5 on 2027-01-01 and confirmed them as passed. As before, the report
covers the whole trial, not each line: the settings button was hard to see and the look less refined
than RustTaskManager, both changed the same day, and "everything else is fine".

### Stage 2, removal

The list for the trial, first with the demo and then with the program on a dedicated temporary
folder.

| Check | Result |
| --- | --- |
| Nested selection kept between folders and search | No fault reported |
| Both permanent actions, refused once and accepted once | No fault reported |
| Zip cancelled while it runs | No fault reported |
| Refused refresh after an action, on Weather Kites | No fault reported |
| Operations journal by button and by row menu | No fault reported |
| Keyboard only | No fault reported |
| Narrator | Not mentioned in the report |
| High contrast | No fault reported |
| 150% scaling | No fault reported |
| Real program: one item to the Bin, one zip, one restore from Windows | No fault reported |

### Stage 3, suggestions

`the_window_suggests_what_the_command_line_does` compares the window with `gigasift suggest` on one
folder. The list for the trial, with the demo, then only reading on a real drive.

| Check | Result |
| --- | --- |
| Reasons and consequences are clear | No fault reported |
| Safe items selected when the search ends, then deselected | No fault reported |
| Search stopped and started again | No fault reported |
| Suggested zip, and the one that waits for another removal | No fault reported |
| From the suggestions to Review and free up | No fault reported |
| Real drive: reading only | No fault reported |

### Stage 4, duplicates

`the_window_finds_the_duplicates_of_the_command_line` compares the window with `gigasift duplicates`
on one folder. The developer tried the demo with the mouse and with the keyboard alone, up to the
simulated move, and the real program on a folder with two copies of an image, without moving any.
The list for the trial, with the demo, then on a dedicated temporary folder.

| Check | Result |
| --- | --- |
| Search in the whole scan and in one folder | No fault reported |
| Search stopped and started again | No fault reported |
| Picture of an image, type of any other file | No fault reported |
| The copy proposed to stay and its reason are clear | No fault reported |
| The last copy cannot be selected and says why | No fault reported |
| Real program: one copy to the Bin | No fault reported |

### Stage 5, map and settings

`the_change_journal_only_grows` enlarges a real change journal on a virtual disk of GitHub, never
on a developer's PC. The developer tried the demo with the mouse and with the keyboard at 150%.
The list for the trial, with the demo, then with the program.

| Check | Result |
| --- | --- |
| Map: a click shows, the box or Ctrl and a click select, a double click enters | No fault reported |
| Map with the keyboard alone: arrows, Space, Enter, Backspace | No fault reported |
| Same place and same selection in Folders and in the map | No fault reported |
| Colors are easy to tell apart, in light and dark | No fault reported |
| A changed threshold changes the suggestions | No fault reported |
| `Always ignore`, then suggested again from the settings | No fault reported |
| The change journal is explained clearly (demo with `--admin`) | No fault reported |

### Programs

The five real uninstalls and the two whole commands run only on GitHub, with `virtual-disk.yml` and
`only=programs`: their programs are made by the tests. The tests of the window and its demo use
invented programs, read no registry and start nothing. The developer tried the demo with the mouse
and with the keyboard: the list, the question, the wait, the end, the review of the folders that
were left, and the menu of a folder that leads to its program.
The list for the trial, with the demo, then with a program chosen by the user.

| Check | Result |
| --- | --- |
| List, order, search and components | To be tried |
| A question answered with no, also with Esc | To be tried |
| Demo: uninstall, freed space, folders that were left | To be tried |
| Demo: the wait for an uninstaller is stopped | To be tried |
| From the suggestions and from the menu of a folder to the programs | To be tried |
| Real program uninstalled | To be tried |
| Real Store app uninstalled | To be tried |

### Compressing in place

`window_compresses_and_brings_back_where_it_can` does it on a virtual disk of GitHub. The demo
compresses files that do not exist. The developer tried it through the interface that screen readers
use: from the menu of a folder, from the programs and from the suggestions, with the work left
running, a refresh at the end, and the window closed meanwhile.
The list for the trial, with the demo, then with a program chosen by the user.

| Check | Result |
| --- | --- |
| The question is clear: space, what changes, what does not | To be tried |
| Demo: compressed, then brought back | To be tried |
| Demo: the work is stopped, and the window used meanwhile | To be tried |
| Suggestions: one program, then all of them | To be tried |
| Real program: compressed, used, brought back | To be tried |
