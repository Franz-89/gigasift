# Third-party notices

The following code is adapted from RustTaskManager by Franz-89, copyright
2026. RustTaskManager offers it under MIT or Apache-2.0. The copies here use
the MIT license in [LICENSE-MIT](../../LICENSE-MIT).

| Here | RustTaskManager source | Adapted code |
|---|---|---|
| `build.rs` | `crates/rtm/build.rs` | Windows manifest settings |
| `src/metrics.rs` | `crates/rtm-ui/src/metrics.rs` | DIP geometry and conversion |
| `src/theme.rs` | `crates/rtm-ui/src/theme.rs` | Palette, contrast, Windows preferences, and title and menu modes |
| `src/gfx.rs` | `crates/rtm-ui/src/gfx.rs` | DirectWrite text, aligned tabular styles, and clipping, GDI bitmap access, pixel blending, and tests |
| `src/gfx/glass.rs` | `crates/rtm-ui/src/gfx/glass.rs` | Ambient wash, floating glass, rounded solid panels, and raster tests |
| `src/window.rs` | `crates/rtm-ui/src/window.rs` | HWND and STA setup, message loop, DPI handling, and teardown |
| `src/main.rs` | `crates/rtm/src/main.rs` | Release subsystem declaration |
| `src/background.rs` | `crates/rtm-ui/src/background.rs` | Payload-free worker wakeup |
| `src/chrome.rs` | `crates/rtm-ui/src/chrome.rs` | Search field, bar, and status capsule geometry |
| `src/grid.rs` | `crates/rtm-ui/src/grid.rs` | Viewport, clipped row painting, and scrollbar geometry |
| `src/chrome.rs` | `crates/rtm-ui/src/views/services.rs`, `crates/rtm-ui/src/views/performance.rs`, `docs/ui-design.md` | Centered button labels, hover colors, and card styling |
| `src/input.rs`, `src/grid.rs`, `../unhoard-app/src/rows.rs` | `crates/rtm-ui/src/table.rs` | Navigation, header hit tests, and sort indicators |
| `src/menus.rs` | `crates/rtm-ui/src/menus.rs` | Native popup ownership and dispatch |
| `src/tooltip.rs` | `crates/rtm-ui/src/tooltip.rs` | Delayed hover, wrapping, and placement |
| `../unhoard-win/src/elevation.rs` | `crates/rtm-ui/src/actions_ui.rs`, `crates/rtm-ui/src/integration/single_instance.rs` | Shell launch, process identity checks, session mutex, SID, and peer activation |
