# Windows window verification

## Off-screen measurements

The page test sends 1,000 sequential requests for 64 rows out of 300,000 synthetic siblings. It
starts at the last page and steps back by 271 rows. Each sample starts before the viewport request
and ends when the worker's queued page is available through `WindowApp`. The cold page starts
with an already built tree and includes opening the scan, the first sort and delivery of the page.

The frame test uses the same scroll positions at 144 DPI with varied sizes, file counts and dates.
It warms up once, then times from the start of layout to the end of composition in a reused
1650 × 2502 off-screen bitmap, including `GdiFlush`. It also times the first frame after the Name
sort arrives.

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
| Page p50 / p95 / p99 | 0.105 / 0.122 / 0.153 ms |
| Cold page | 85.1 ms |
| Frame p50 / p95 / p99 | 9.0 / 12.5 / 13.2 ms |
| First frame after sorting by Name | 8.8 ms |

The live window was observed at 323 MB after a scan of 2.4 million files.

The worker and WinHost check passed on GitHub on 2026-12-31. Repeat it with `virtual-disk.yml` and `only=scan`. The existing jobs run
it on 4 KiB NTFS with and without administrator rights, and on exFAT and ReFS using folder walks.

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
