# Third-party notices

The following code is adapted from RustTaskManager by Franz-89, copyright
2026. RustTaskManager offers it under MIT or Apache-2.0. The copies here use
the MIT license in [LICENSE-MIT](../../LICENSE-MIT).

| Here | RustTaskManager source | Adapted code |
|---|---|---|
| `build.rs` | `crates/rtm/build.rs` | Windows manifest settings |
| `src/metrics.rs` | `crates/rtm-ui/src/metrics.rs` | DIP geometry and conversion |
| `src/theme.rs` | `crates/rtm-ui/src/theme.rs` | Palette, contrast, Windows preferences, and title and menu modes |
| `src/gfx.rs` | `crates/rtm-ui/src/gfx.rs` | DirectWrite text and clip handling, GDI bitmap access, pixel blending, and tests |
| `src/gfx/glass.rs` | `crates/rtm-ui/src/gfx/glass.rs` | Ambient wash, floating glass, and raster tests |
| `src/window.rs` | `crates/rtm-ui/src/window.rs` | HWND and STA setup, message loop, DPI handling, and teardown |
| `src/main.rs` | `crates/rtm/src/main.rs` | Release subsystem declaration |
