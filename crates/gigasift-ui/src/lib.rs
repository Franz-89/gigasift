#![cfg(windows)]

mod background;
mod chrome;
mod duplicates;
mod gfx;
mod grid;
pub mod input;
mod map;
mod menus;
mod metrics;
mod model;
mod programs;
mod review;
mod settings;
mod shrink;
mod side;
mod suggestions;
mod theme;
mod tooltip;
mod uia;
mod window;

pub use grid::viewport_for;
pub use model::{RefreshDecision, RefreshState, RefreshTrigger, on_refresh_trigger};
pub use uia::{
    AccessAction, AccessBounds, AccessId, AccessKind, AccessLayout, AccessNode, AccessSnapshot,
    accessibility_intent, accessibility_snapshot,
};
pub use window::{
    ElevationAction, ElevationInput, ElevationIntent, ElevationState, elevation_intent,
};
pub use window::{run, run_window};
