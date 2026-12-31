# Windows window verification

## Off-screen measurements

The test sends 1,000 sequential requests for 64 rows from 300,000 synthetic siblings at 144 DPI.
It starts at the last page and steps back by 271 rows. The page clock starts before submission and
stops when the real worker's queued reply is installed in the window's page model. The frame clock
covers composition into the reused off-screen bitmap through `GdiFlush`. Layout and screen
presentation are outside that interval. The test warms up the renderer once before sampling.

The first sort is timed from allocating its ascending slots to allocating the inverse positions.
The cold page starts with an already built tree and includes the initial worker request, sort and
page delivery. The reordered frame starts after the new Name order arrives. Memory is the live Rust
heap increase from before building the tree to after the first page, before creating the bitmap.

In debug builds and CI, the test checks 1,000 pages, at most 64 rows per page, 64,000 formatted
rows, zero extra wide orders, and zero disk-facing host calls during scrolling. It counts wide
orders by their inverse-position allocation and checks this counter on both cold column orders.
The app's wide-folder unit test also checks the sort and row-visit counters directly.

On a Windows developer PC, run the scale test alone to measure. Set `UNHOARD_MEASURE=1` to enforce
the p95 targets of 8 ms per page and 16.7 ms per frame.

```powershell
$env:UNHOARD_MEASURE = '1'
cargo test --release -p unhoard-ui --test scroll_scale -- --exact scrolling_at_scale_builds_only_the_requested_pages --nocapture
Remove-Item Env:UNHOARD_MEASURE
```

| Check | Sandbox, Windows x64 10.0.19045, 144 DPI | Follow-up |
| --- | --- | --- |
| Page p50 / p95 / p99 | 0.171 / 0.216 / 0.259 ms | to be measured |
| Frame p50 / p95 / p99 | 7.026 / 9.143 / 11.265 ms | to be measured |
| First sort | 75.189 ms | to be measured |
| Cold page | 84.173 ms | to be measured |
| First frame after sorting by Name | 11.200 ms | to be measured |
| Live Rust heap increase | 35,145,040 bytes | to be measured |
| Visual compatibility on Windows 10 1809 and Windows 11 | to be measured | to be measured on ARM64 |
| WinHost refresh on virtual NTFS, exFAT and ReFS | to be measured in GitHub Actions | |

Run `virtual-disk.yml` with `only=scan` for the worker and WinHost check. The existing jobs run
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

| Check | Result |
| --- | --- |
| Change drives during a slow scan and cancel a scan | |
| F5 finds a new file, and a refused refresh keeps the previous rows | |
| Jump to the last row | |
| Search, including visible control and direction escapes | |
| Keyboard navigation and sorting | |
| Narrator | |
| High contrast | |
| Light theme | |
| Dark theme | |
| 150% scaling and moving between two monitors | |
| Accept the Windows administrator prompt | |
| Refuse the Windows administrator prompt | |
| Open in Explorer | |
| Copy path | |
| Choose a folder | |
