# Windows window verification

## Off-screen measurements

The page test sends 1,000 sequential requests for 64 rows out of 300,000 synthetic siblings. It
starts at the last page and steps back by 271 rows. Each sample starts before the viewport request
and ends when the worker's queued page is available through `WindowApp`. The cold page starts
with an already built tree and includes opening the scan, the first sort and delivery of the page.

The frame test uses the same scroll positions at 144 DPI with varied sizes, file counts and dates.
It warms up once, then times from the start of layout to the end of composition in a reused
1650 × 2559 off-screen bitmap, including `GdiFlush`. It also times the first frame after the Name
sort arrives.

Both tests then look at the suggestions. The page test repeats the same scrolling while a search
reads the whole tree without a pause on its own thread, and checks that the search is still running
at the end. The frame test moves through the page of the suggestions at 1650 × 1000, where each
frame lays out again the text of the current row.

The page test checks 1,000 pages with 64 rows each, 64,000 formatted rows, zero extra wide orders
and zero disk-facing host calls during scrolling. It counts wide orders by the allocation of their
inverse positions. Debug builds and CI check the counters without timing.

Run the tests separately on a Windows developer PC. Set `UNHOARD_MEASURE=1` to enforce the p95
targets of 8 ms per page and 16.7 ms per frame.

```powershell
$env:UNHOARD_MEASURE = '1'
cargo test --release -p unhoard-ui --test scroll_scale -- --nocapture
cargo test --release -p unhoard-ui --lib model::fixture::scrolling_frame_time -- --ignored --exact --nocapture
Remove-Item Env:UNHOARD_MEASURE
```

| Check | Desktop PC, Windows 10 x64 22H2 |
| --- | --- |
| Page p50 / p95 / p99 | 0.096 / 0.109 / 0.143 ms |
| The same while suggestions are looked for | 0.090 / 0.114 / 0.141 ms |
| Cold page | 80.2 ms |
| Frame p50 / p95 / p99 | 9.3 / 12.9 / 13.5 ms |
| First frame after sorting by Name | 8.9 ms |
| Suggestions frame p50 / p95 / p99 | 2.9 / 3.2 / 3.6 ms |

Measured on 2027-01-01, with the tabs of stage 3 above the list.

The live window was observed at 323 MB after a scan of 2.4 million files.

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
cargo run --release -p unhoard-ui --example window_fixture
```

Use `cargo run --release -p unhoard-ui` with a dedicated temporary sample folder for the Windows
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

### Stage 2, removal

To be tried by the user, first with the demo and then with the program on a dedicated temporary
folder.

| Check | Result |
| --- | --- |
| Nested selection kept between folders and search | Not tried yet |
| Both permanent actions, refused once and accepted once | Not tried yet |
| Zip cancelled while it runs | Not tried yet |
| Refused refresh after an action, on Weather Kites | Not tried yet |
| Operations journal by button and by row menu | Not tried yet |
| Keyboard only | Not tried yet |
| Narrator | Not tried yet |
| High contrast | Not tried yet |
| 150% scaling | Not tried yet |
| Real program: one item to the Bin, one zip, one restore from Windows | Not tried yet |

### Stage 3, suggestions

`the_window_suggests_what_the_command_line_does` compares the window with `unhoard suggest` on one
folder. To be tried by the user with the demo, then only read on a real drive, confirming nothing.

| Check | Result |
| --- | --- |
| Reasons and consequences are clear | Not tried yet |
| Safe items selected when the search ends, then deselected | Not tried yet |
| Search stopped and started again | Not tried yet |
| Suggested zip, and the one that waits for another removal | Not tried yet |
| From the suggestions to Review and free up | Not tried yet |
| Real drive: reading only | Not tried yet |
