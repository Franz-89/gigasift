//! Delayed hover cards for display-safe text.

use crate::{gfx::Graphics, metrics::Rect, theme::Theme};
use std::time::{Duration, Instant};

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
    due: Option<Instant>,
}

impl Tooltip {
    pub fn hover(&mut self, target: Option<Help>, now: Instant) -> bool {
        if self.target == target {
            return false;
        }
        self.due = target.as_ref().map(|_| now + DELAY);
        self.target = target;
        true
    }

    pub fn due(&self) -> Option<Instant> {
        self.due
    }

    pub fn fire(&mut self, now: Instant) -> bool {
        if self.due.is_some_and(|due| now >= due) {
            self.due = None;
            true
        } else {
            false
        }
    }

    pub fn visible(&self) -> Option<Help> {
        self.target.clone().filter(|_| self.due.is_none())
    }
}

pub(crate) fn paint(
    gfx: &mut Graphics,
    help: &Help,
    bounds: Rect,
    theme: Theme,
) -> windows_core::Result<()> {
    let width = bounds.width().min(MAX_WIDTH);
    let capacity = ((bounds.height() - 2.0 * PAD) / LINE).floor().max(0.0) as usize;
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
    let below = help.anchor.bottom + GAP;
    let top = if below + height <= bounds.bottom {
        below
    } else {
        help.anchor.top - GAP - height
    }
    .clamp(bounds.top, bounds.bottom - height);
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
