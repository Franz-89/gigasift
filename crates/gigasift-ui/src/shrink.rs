//! The panel that asks about compressing in place, and tells how it goes and how it went. It
//! stands below the page, which can be used meanwhile.

use gigasift_app::{
    shrink::{ShrinkId, Shrinking, Stage},
    text::{ShrinkNote, TextKey, format_size, shrink_text, shrink_title, text},
};

use crate::{
    chrome::{Emphasis, Hit, Visual, button_lines, focus_color, line, panel, wrap},
    gfx::{Graphics, Text, TextStyle},
    grid::bar,
    input::Focus,
    metrics::{Point, Rect},
    model::Model,
    theme::Theme,
    tooltip::Help,
    uia::{AccessBounds, AccessId, AccessKind, AccessNode},
};

const LINE: f32 = 18.0;
const INSET: f32 = 14.0;
const GAP: f32 = 8.0;
const BUTTON: f32 = 30.0;
const BAR: f32 = 6.0;
/// Longer lines are hard to follow.
const WIDEST: f32 = 860.0;

/// What the buttons do.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ShrinkPress {
    /// Closes the panel, or stops the work.
    Leave,
    Start(ShrinkId),
}

#[derive(Clone)]
struct Button {
    press: ShrinkPress,
    label: String,
    rect: Rect,
    enabled: bool,
}

#[derive(Clone)]
pub(crate) struct ShrinkLayout {
    pub bounds: Rect,
    /// The title comes first.
    lines: Vec<(Rect, TextStyle, String)>,
    /// All of the text, if not all of it fits.
    clipped: Option<String>,
    progress: Option<(Rect, f32, String)>,
    buttons: Vec<Button>,
}

/// What each button says and does, and whether it can now. The first one changes nothing.
fn buttons(model: &Model, shrinking: &Shrinking) -> Vec<(ShrinkPress, TextKey, bool)> {
    let starts = shrinking.can_start();
    let leave = match &shrinking.stage {
        Stage::Ended(_) => TextKey::Shrink(ShrinkNote::Close),
        Stage::Asking(_) if !starts => TextKey::Shrink(ShrinkNote::Close),
        Stage::Estimating | Stage::Asking(_) | Stage::Working { .. } => TextKey::Cancel,
    };
    let stopping = matches!(shrinking.stage, Stage::Working { stopping: true, .. });
    let mut all = vec![(ShrinkPress::Leave, leave, !stopping)];
    if starts {
        let label = TextKey::Shrink(ShrinkNote::Start(shrinking.way));
        let start = ShrinkPress::Start(shrinking.id);
        all.push((start, label, model.can_shrink()));
    }
    all
}

/// How far the work is, from zero to one.
fn part(done: u64, total: u64) -> f32 {
    if total == 0 {
        return 0.0;
    }
    (done as f64 / total as f64).min(1.0) as f32
}

impl ShrinkLayout {
    /// At the bottom of `area`, which it can fill.
    pub fn new(area: Rect, model: &Model, measure: &mut Text) -> Option<Self> {
        let shrinking = model.view.shrinking.as_ref()?;
        let locale = model.locale;
        let inner = area.inset(INSET, INSET);
        let width = inner.width().min(WIDEST);
        let title = wrap(&shrink_title(locale, shrinking), width, |text| {
            measure.styled_width(text, TextStyle::Header)
        });
        let said = shrink_text(locale, shrinking);
        let mut words = Vec::new();
        for text in &said {
            words.extend(wrap(text, width, |text| measure.width(text)));
        }
        let working = match shrinking.stage {
            Stage::Working { done, total, .. } => Some((done, total)),
            _ => None,
        };
        let progress_height = working.map_or(0.0, |_| LINE + BAR + GAP);
        let fixed = 2.0 * INSET + title.len() as f32 * LINE + progress_height + GAP + BUTTON;
        let room = ((area.height() - fixed) / LINE).floor().max(0.0) as usize;
        let clipped = (words.len() > room).then(|| said.join("\n"));
        words.truncate(room);
        let height = fixed + words.len() as f32 * LINE;
        let bounds = Rect {
            top: area.bottom - height,
            ..area
        };
        let inner = bounds.inset(INSET, INSET);
        let title = title.into_iter().map(|text| (TextStyle::Header, text));
        let words = words.into_iter().map(|text| (TextStyle::Body, text));
        let lines: Vec<_> = (title.chain(words).enumerate())
            .map(|(index, (style, text))| (line(inner, index as f32 * LINE, LINE), style, text))
            .collect();
        let progress = working.map(|(done, total)| {
            let top = inner.top + lines.len() as f32 * LINE + 4.0;
            let part = part(done, total);
            let [done, total] = [done, total].map(|bytes| format_size(locale, bytes));
            let said = format!("{}%  ·  {done} / {total}", (part * 100.0) as u32);
            (Rect { top, ..inner }, part, said)
        });
        let mut left = inner.left;
        let buttons = buttons(model, shrinking);
        let buttons = buttons.into_iter().map(|(press, key, enabled)| {
            let label = text(locale, key);
            let width = measure.styled_width(&label, TextStyle::Center).ceil() + 28.0;
            let top = inner.bottom - BUTTON;
            let rect = Rect::new(left, top, left + width, inner.bottom);
            left = rect.right + GAP;
            Button {
                press,
                label,
                rect,
                enabled,
            }
        });
        Some(Self {
            bounds,
            lines,
            clipped,
            progress,
            buttons: buttons.collect(),
        })
    }

    /// The buttons that can be pressed.
    pub fn controls(&self) -> impl Iterator<Item = Focus> {
        let buttons = self.buttons.iter().zip(0..);
        let enabled = buttons.filter(|(button, _)| button.enabled);
        enabled.map(|(_, index)| Focus::Shrink(index))
    }

    pub fn focus_hit(&self, index: u8) -> Option<Hit> {
        let button = self.buttons.get(usize::from(index))?;
        button.enabled.then_some(Hit::Shrink(button.press))
    }

    pub fn hit(&self, point: Point) -> Option<Hit> {
        let mut buttons = self.buttons.iter();
        let button = buttons.find(|button| button.enabled && button.rect.contains(point))?;
        Some(Hit::Shrink(button.press))
    }

    /// The focus of the button that does this.
    pub fn focus_of(&self, press: ShrinkPress) -> Focus {
        let slot = self.buttons.iter().position(|button| button.press == press);
        Focus::Shrink(slot.unwrap_or(0) as u8)
    }

    pub fn help_at(&self, point: Point) -> Option<Help> {
        let message = self.clipped.clone()?;
        self.bounds.contains(point).then_some(Help {
            anchor: self.bounds,
            message,
        })
    }

    pub fn paint(
        &self,
        gfx: &mut Graphics,
        model: &Model,
        theme: Theme,
        hovered: Option<Hit>,
        pressed: Option<Hit>,
    ) -> windows_core::Result<()> {
        let rim = focus_color(theme, theme.surface, theme.text);
        panel(gfx, self.bounds, 10.0, theme.surface, rim, 1.0);
        for (place, style, text) in &self.lines {
            gfx.styled(text, *place, *style, theme.text)?;
        }
        if let Some((place, part, said)) = &self.progress {
            bar(gfx, line(*place, 0.0, BAR), *part, theme);
            gfx.text(said, line(*place, BAR + 2.0, LINE), theme.secondary)?;
        }
        for (button, index) in self.buttons.iter().zip(0..) {
            let hit = Hit::Shrink(button.press);
            let emphasis = match button.press {
                ShrinkPress::Start(_) => Emphasis::Default,
                ShrinkPress::Leave => Emphasis::Plain,
            };
            button_lines(
                gfx,
                button.rect,
                std::slice::from_ref(&button.label),
                theme,
                Visual::new(hit, button.enabled, hovered, pressed),
                button.enabled && model.focus_indicator(Focus::Shrink(index)),
                emphasis,
            )?;
        }
        Ok(())
    }

    pub fn access_nodes(
        &self,
        model: &Model,
        screen: impl Fn(Rect) -> AccessBounds,
    ) -> Vec<AccessNode> {
        let Some(shrinking) = &model.view.shrinking else {
            return Vec::new();
        };
        let title = shrink_title(model.locale, shrinking);
        let mut panel = AccessNode::new(
            AccessId::Shrink,
            AccessKind::Text,
            title.clone(),
            screen(self.bounds),
        );
        // Read aloud after the title, as it appears.
        panel.detail = shrink_text(model.locale, shrinking).join(" ");
        if !panel.detail.is_empty() {
            panel.name = format!("{title} {}", panel.detail);
        }
        let mut nodes = vec![panel];
        if let Some((place, part, said)) = &self.progress {
            let mut node = AccessNode::new(
                AccessId::ShrinkProgress,
                AccessKind::Progress,
                title,
                screen(line(*place, 0.0, BAR + 2.0 + LINE)),
            );
            node.detail.clone_from(said);
            node.position = (part * 10.0) as u64;
            nodes.push(node);
        }
        for (button, index) in self.buttons.iter().zip(0..) {
            let focus = Focus::Shrink(index);
            let mut node = AccessNode::new(
                AccessId::Control(focus),
                AccessKind::Button,
                button.label.clone(),
                screen(button.rect),
            );
            node.enabled = button.enabled;
            node.tab = button.enabled.then_some(focus);
            nodes.push(node);
        }
        nodes
    }
}
