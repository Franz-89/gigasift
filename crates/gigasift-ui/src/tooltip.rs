//! Delayed hover cards for display-safe text.

use crate::{gfx::Graphics, metrics::Rect, theme::Theme};
use std::time::Duration;

pub(crate) const DELAY: Duration = Duration::from_millis(500);
const MAX_WIDTH: f32 = 360.0;
const PAD: f32 = 10.0;
const LINE: f32 = 18.0;
const GAP: f32 = 6.0;

#[derive(Clone, PartialEq)]
pub(crate) struct Help {
    pub anchor: Rect,
    pub message: String,
}

#[derive(Default)]
pub(crate) struct Tooltip {
    target: Option<Help>,
    pending: bool,
}

impl Tooltip {
    pub fn hover(&mut self, target: Option<Help>) -> bool {
        if self.target == target {
            return false;
        }
        self.pending = target.is_some();
        self.target = target;
        true
    }

    pub fn active(&self) -> bool {
        self.target.is_some()
    }

    pub fn fire(&mut self) -> bool {
        std::mem::take(&mut self.pending)
    }

    pub fn visible(&self) -> Option<Help> {
        self.target.clone().filter(|_| !self.pending)
    }
}

pub(crate) fn paint(
    gfx: &mut Graphics,
    help: &Help,
    bounds: Rect,
    theme: Theme,
) -> windows_core::Result<()> {
    let width = bounds.width().min(MAX_WIDTH);
    let (above, below) = tooltip_edges(help.anchor, bounds);
    let room = (above - bounds.top).max(bounds.bottom - below);
    let capacity = ((room - 2.0 * PAD) / LINE).floor().max(0.0) as usize;
    if width <= 2.0 * PAD || capacity == 0 {
        return Ok(());
    }
    let mut lines = Vec::new();
    let mut remaining = help.message.as_str();
    while !remaining.is_empty() && lines.len() < capacity {
        let mut end = 0;
        let mut word_end = 0;
        for (start, ch) in remaining.char_indices() {
            if ch == '\n' {
                break;
            }
            if ch == ' ' && start > 0 {
                word_end = start;
            }
            let next = start + ch.len_utf8();
            if end > 0 && gfx.width(&remaining[..next]) > width - 2.0 * PAD {
                end = if word_end > 0 { word_end } else { end };
                break;
            }
            end = next;
        }
        lines.push(remaining[..end].to_owned());
        remaining = remaining[end..].trim_start_matches([' ', '\n']);
    }
    if !remaining.is_empty()
        && let Some(last) = lines.last_mut()
    {
        last.push('\u{2026}');
    }
    let width =
        (lines.iter().map(|line| gfx.width(line)).fold(0.0, f32::max) + 2.0 * PAD).min(width);
    let height = lines.len() as f32 * LINE + 2.0 * PAD;
    let left = help.anchor.left.min(bounds.right - width).max(bounds.left);
    let Some(top) = tooltip_top(help.anchor, bounds, height) else {
        return Ok(());
    };
    let rect = Rect::new(left, top, left + width, top + height);
    gfx.round(rect, 8.0, theme.text);
    gfx.round(rect.inset(1.0, 1.0), 7.0, theme.surface);
    for (index, line) in lines.iter().enumerate() {
        let y = top + PAD + index as f32 * LINE;
        gfx.text(
            line,
            Rect::new(left + PAD, y, rect.right - PAD, y + LINE),
            theme.text,
        )?;
    }
    Ok(())
}

fn tooltip_top(anchor: Rect, bounds: Rect, height: f32) -> Option<f32> {
    let (above, below) = tooltip_edges(anchor, bounds);
    if below + height <= bounds.bottom {
        Some(below)
    } else {
        let top = above - height;
        (top >= bounds.top).then_some(top)
    }
}

fn tooltip_edges(anchor: Rect, bounds: Rect) -> (f32, f32) {
    (
        (anchor.top - GAP).max(bounds.top).min(bounds.bottom),
        (anchor.bottom + GAP).max(bounds.top).min(bounds.bottom),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn early_timer_reveals_once_and_dismissal_cancels_pending_help() {
        let mut tooltip = Tooltip::default();
        let help = Help {
            anchor: Rect::new(10.0, 20.0, 200.0, 40.0),
            message: "Help".into(),
        };
        tooltip.hover(Some(help.clone()));
        assert!(tooltip.fire());
        assert!(tooltip.visible().as_ref() == Some(&help));
        assert!(!tooltip.fire());
        tooltip.hover(None);
        tooltip.hover(Some(help));
        assert!(tooltip.hover(None));
        assert!(!tooltip.fire());
        assert!(tooltip.visible().is_none());
    }

    #[test]
    fn tooltip_never_uses_space_across_the_anchor() {
        let bounds = Rect::new(12.0, 48.0, 450.0, 248.0);
        let row = |top| Rect::new(12.0, top, 450.0, top + 24.0);
        assert_eq!(tooltip_top(row(48.0), bounds, 74.0), Some(78.0));
        assert_eq!(tooltip_top(row(215.0), bounds, 74.0), Some(135.0));
        assert_eq!(tooltip_top(row(135.0), bounds, 90.0), None);
    }
}
