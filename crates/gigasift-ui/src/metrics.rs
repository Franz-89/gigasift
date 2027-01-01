pub(crate) const DEFAULT_WIDTH: f32 = 1100.0;
pub(crate) const DEFAULT_HEIGHT: f32 = 720.0;
pub(crate) const MIN_WIDTH: f32 = 460.0;
pub(crate) const MIN_HEIGHT: f32 = 400.0;
const DEFAULT_DPI: u32 = 96;
pub(crate) const TOP: f32 = 48.0;
pub(crate) const TOP_PAD: f32 = 12.0;
pub(crate) const TAB_TEXT: f32 = 13.0;
pub(crate) const BODY_TEXT: f32 = 12.0;

#[derive(Clone, Copy, PartialEq)]
pub(crate) struct Point {
    pub(crate) x: f32,
    pub(crate) y: f32,
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) struct Rect {
    pub(crate) left: f32,
    pub(crate) top: f32,
    pub(crate) right: f32,
    pub(crate) bottom: f32,
}

impl Rect {
    pub(crate) const fn new(left: f32, top: f32, right: f32, bottom: f32) -> Self {
        Self {
            left,
            top,
            right,
            bottom,
        }
    }

    pub(crate) fn width(self) -> f32 {
        (self.right - self.left).max(0.0)
    }

    pub(crate) fn height(self) -> f32 {
        (self.bottom - self.top).max(0.0)
    }

    pub(crate) fn inset(self, x: f32, y: f32) -> Self {
        Self::new(self.left + x, self.top + y, self.right - x, self.bottom - y)
    }

    pub(crate) fn contains(self, point: Point) -> bool {
        (self.left..self.right).contains(&point.x) && (self.top..self.bottom).contains(&point.y)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Dpi(u32);

impl Dpi {
    pub(crate) fn new(value: u32) -> Self {
        Self(if value == 0 { DEFAULT_DPI } else { value })
    }

    pub(crate) fn pixels(self, dip: f32) -> i32 {
        (dip * self.scale()).round() as i32
    }

    pub(crate) fn scale(self) -> f32 {
        self.0 as f32 / DEFAULT_DPI as f32
    }

    pub(crate) fn dips(self, px: i32) -> f32 {
        px as f32 / self.scale()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scales_design_metrics_in_physical_pixels() {
        let dpi = Dpi::new(144);
        assert_eq!(dpi.pixels(24.0), 36);
        assert_eq!(dpi.pixels(TOP), 72);
        assert_eq!(dpi.dips(72), TOP);
        assert_eq!(Dpi::new(0), Dpi::new(96));
    }
}
