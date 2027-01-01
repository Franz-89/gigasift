use super::{Color, Dpi, PixelRect as Px, Surface, Theme, blend, pixel};

pub(super) struct Material {
    theme: Theme,
    width: usize,
    height: usize,
    ramp: Vec<u32>,
    scratch: Scratch,
    layer: Layer,
    /// Made once for each size, as the same few shapes are drawn on every frame.
    shadows: Kept<(i32, i32, u8), Shadow>,
    rims: Kept<(i32, i32, i32, bool), Rim>,
}

struct Kept<K, V>(Vec<(K, V)>);

impl<K: PartialEq, V> Kept<K, V> {
    /// More than one page has. A window that is being resized asks for new ones all the time.
    const MOST: usize = 16;

    fn get(&mut self, key: K, make: impl FnOnce() -> V) -> &V {
        let index = self.0.iter().position(|(known, _)| *known == key);
        let index = index.unwrap_or_else(|| {
            if self.0.len() == Self::MOST {
                self.0.remove(0);
            }
            self.0.push((key, make()));
            self.0.len() - 1
        });
        &self.0[index].1
    }
}

#[derive(Default)]
struct Scratch {
    capture: Vec<u32>,
    wide: Vec<u64>,
    swap: Vec<u64>,
    texels: Vec<u32>,
    row: Vec<u32>,
}

#[derive(Default)]
struct Layer {
    rows: Vec<u32>,
    texels: usize,
}

impl Material {
    pub(super) fn new(width: i32, height: i32, theme: Theme) -> Self {
        let (width, height) = (width as usize, height as usize);
        // A diagonal wash needs only a ramp and a different offset on each row.
        let ramp = if theme.high_contrast {
            Vec::new()
        } else {
            (0..2 * width)
                .map(|x| {
                    let t = x as f32 / (2 * width) as f32;
                    let opacity = if theme.dark {
                        0.10 * (1.0 - t).powi(5)
                    } else {
                        0.05 * (1.0 - t)
                    };
                    pixel(theme.background.mix(theme.accent, opacity))
                })
                .collect()
        };
        Self {
            theme,
            width,
            height,
            ramp,
            scratch: Scratch::default(),
            layer: Layer::default(),
            shadows: Kept(Vec::new()),
            rims: Kept(Vec::new()),
        }
    }

    pub(super) fn restore(&self, surface: &mut Surface<'_>, area: Px) {
        if area.is_empty() {
            return;
        }
        let left = area.left as usize;
        let right = area.right as usize;
        for y in area.top..area.bottom {
            let row = &mut surface.row(y)[left..right];
            if self.theme.high_contrast {
                row.fill(pixel(self.theme.background));
            } else {
                let start = y as usize * self.width / self.height;
                row.copy_from_slice(&self.ramp[start + left..start + right]);
            }
        }
    }

    pub(super) fn draw(
        &mut self,
        surface: &mut Surface<'_>,
        rect: Px,
        clip: Px,
        radius: i32,
        dpi: Dpi,
        shadow: bool,
    ) {
        let theme = self.theme;
        let clip = clip.intersect(surface.bounds());
        let vis = rect.intersect(clip);
        if vis.is_empty() {
            return;
        }
        let radius = limit_radius(rect, radius);
        let glass = theme.transparent && !theme.high_contrast;
        let rq = dpi.pixels(1.75).max(1) as usize;
        let margin = 6 * rq as i32;
        let area = Px {
            left: rect.left - margin,
            top: rect.top - margin,
            right: rect.right + margin,
            bottom: rect.bottom + margin,
        }
        .intersect(clip);
        let shape = (rect, vis, area);
        if glass {
            // Capture first, while the pixels behind the shape are still intact.
            let size = downsample(surface, area, &mut self.scratch.capture);
            self.layer.build(&mut self.scratch, theme, shape, size, rq);
        }

        let r = radius;
        for (left, top) in [
            (rect.left, rect.top),
            (rect.right - r, rect.top),
            (rect.left, rect.bottom - r),
            (rect.right - r, rect.bottom - r),
        ] {
            self.restore(
                surface,
                Px {
                    left,
                    top,
                    right: left + r,
                    bottom: top + r,
                }
                .intersect(clip),
            );
        }

        let quad = corner_mask(r, theme.high_contrast);
        if shadow && !theme.high_contrast {
            let peak = if theme.dark { 77 } else { 36 };
            let spread = dpi.pixels(8.0).max(1);
            let shadow = self
                .shadows
                .get((r, spread, peak), || Shadow::new(r, spread, peak));
            shadow.paint(surface, rect, clip, dpi.pixels(2.5));
        }
        if glass {
            self.layer
                .composite(surface, &mut self.scratch.row, shape, r, &quad);
        } else {
            fill_solid(surface, rect, clip, r, pixel(theme.surface), &quad);
        }
        if theme.high_contrast {
            outline(surface, rect, clip, r, pixel(theme.border));
        } else {
            let (width, height) = (rect.right - rect.left, rect.bottom - rect.top);
            let key = (width, height, r, theme.dark);
            self.rims
                .get(key, || Rim::new(width, height, r, theme.dark))
                .paint(surface, rect, clip);
        }
    }
}

fn tint_alpha(theme: Theme, worst: Color) -> f32 {
    let mut alpha: f32 = if theme.dark { 0.50 } else { 0.56 };
    while alpha < 1.0 {
        let bg = worst.mix(theme.surface, alpha);
        if theme.secondary.contrast(bg) >= 4.5 && theme.text.contrast(bg) >= 4.5 {
            break;
        }
        alpha = (alpha + 0.05).min(1.0);
    }
    alpha
}
fn limit_radius(rect: Px, r: i32) -> i32 {
    r.min((rect.right - rect.left) / 2)
        .min((rect.bottom - rect.top) / 2)
        .max(0)
}

// At a pixel centre the signed distance to the nearest corner circle is
// the coverage ramp across a one-pixel footprint. Straight spans stay cheap.
fn coverage(dx: i32, dy: i32, r: i32) -> u32 {
    if dx >= r || dy >= r {
        return 255;
    }
    let x = (r - dx) as f32 - 0.5;
    let y = (r - dy) as f32 - 0.5;
    ((r as f32 + 0.5 - (x * x + y * y).sqrt()).clamp(0.0, 1.0) * 255.0 + 0.5) as u32
}

fn corner_mask(radius: i32, crisp: bool) -> Vec<u8> {
    (0..radius * radius)
        .map(|i| {
            let alpha = coverage(i % radius, i / radius, radius);
            if crisp {
                u8::from(alpha >= 128) * 255
            } else {
                alpha as u8
            }
        })
        .collect()
}

pub(super) fn solid(canvas: &mut Surface<'_>, rect: Px, r: i32, color: u32, crisp: bool) {
    let bounds = canvas.bounds();
    let r = limit_radius(rect, r);
    if !rect.intersect(bounds).is_empty() {
        fill_solid(canvas, rect, bounds, r, color, &corner_mask(r, crisp));
    }
}

/// A color laid over what is there, so strong out of 255.
pub(super) fn tint(canvas: &mut Surface<'_>, rect: Px, r: i32, color: u32, strength: u32) {
    let r = limit_radius(rect, r);
    let quad = corner_mask(r, false);
    let vis = rect.intersect(canvas.bounds());
    for y in vis.top..vis.bottom {
        let dy = (y - rect.top).min(rect.bottom - 1 - y);
        let row = canvas.row(y);
        for x in vis.left..vis.right {
            let dx = (x - rect.left).min(rect.right - 1 - x);
            let cover = if dx < r && dy < r {
                u32::from(quad[(dy * r + dx) as usize])
            } else {
                255
            };
            row[x as usize] = blend(row[x as usize], color, cover * strength / 255);
        }
    }
}

pub(super) fn focus_ring(canvas: &mut Surface<'_>, rect: Px, radius: i32, stroke: i32, color: u32) {
    let clip = canvas.bounds();
    for offset in 0..stroke {
        let inner = Px {
            left: rect.left + offset,
            top: rect.top + offset,
            right: rect.right - offset,
            bottom: rect.bottom - offset,
        };
        if !inner.intersect(clip).is_empty() {
            outline(
                canvas,
                inner,
                clip,
                limit_radius(inner, radius - offset),
                color,
            );
        }
    }
}

fn outline(canvas: &mut Surface<'_>, rect: Px, clip: Px, r: i32, color: u32) {
    let a = rect.intersect(clip);
    for y in a.top..a.bottom {
        let dy = (y - rect.top).min(rect.bottom - 1 - y);
        let edge = if dy < r { r.max(1) } else { 1 };
        let l = (rect.left + edge).clamp(a.left, a.right);
        let h = (rect.right - edge).clamp(l, a.right);
        if dy == 0 {
            canvas.fill_span(y, l, h, color);
        }
        let row = canvas.row(y);
        for x in (a.left..l).chain(h..a.right) {
            let dx = (x - rect.left).min(rect.right - 1 - x);
            if coverage(dx, dy, r) >= 128
                && (dx == 0 || dy == 0 || coverage(dx - 1, dy - 1, r - 1) < 128)
            {
                row[x as usize] = color;
            }
        }
    }
}

// Opaque rounded fill using the corner coverage of `r` (r * r bytes).
fn fill_solid(canvas: &mut Surface<'_>, rect: Px, clip: Px, r: i32, color: u32, quad: &[u8]) {
    let vis = rect.intersect(clip);
    for y in vis.top..vis.bottom {
        let dy = (y - rect.top).min(rect.bottom - 1 - y);
        if dy >= r {
            canvas.fill_span(y, vis.left, vis.right, color);
            continue;
        }
        let row = canvas.row(y);
        let left = vis.left.max(rect.left)..vis.right.min(rect.left + r);
        for x in left {
            let cover = quad[(dy * r + x - rect.left) as usize];
            row[x as usize] = blend(row[x as usize], color, u32::from(cover));
        }
        let right = vis.left.max(rect.right - r)..vis.right.min(rect.right);
        for x in right {
            let cover = quad[(dy * r + rect.right - 1 - x) as usize];
            row[x as usize] = blend(row[x as usize], color, u32::from(cover));
        }
        canvas.fill_span(
            y,
            vis.left.max(rect.left + r),
            vis.right.min(rect.right - r),
            color,
        );
    }
}

// The rim is two 1 px rings along the perimeter, an outer hairline and an inner
// specular line. Both fold into one (keep, add) pair per pixel, computed once.
struct RimPx {
    x: i32,
    keep: u16,
    add: u32,
}

struct Rim {
    /// Row offset and end index into `pixels`, for each row that has any.
    rows: Vec<(i32, usize)>,
    pixels: Vec<RimPx>,
}

impl Rim {
    fn new(w: i32, h: i32, r: i32, dark: bool) -> Self {
        let mut pixels = Vec::new();
        let mut rows = Vec::new();
        let (fw, fh) = (w as f32, h as f32);
        for y in 0..h {
            let dy = y.min(h - 1 - y);
            let e = if dy < 2 {
                w
            } else if dy < r {
                r
            } else {
                2
            }
            .min(w);
            let before = pixels.len();
            for x in (0..e).chain((w - e).max(e)..w) {
                let dx = x.min(w - 1 - x);
                let inside = |d: i32| {
                    if dx < d || dy < d {
                        0
                    } else {
                        coverage(dx - d, dy - d, r - d)
                    }
                };
                let (outer, one, two) = (coverage(dx, dy, r), inside(1), inside(2));
                let ring = outer.saturating_sub(one) as f32 / 255.0;
                let spec = one.saturating_sub(two) as f32 / 255.0;
                if ring == 0.0 && spec == 0.0 {
                    continue;
                }
                let t = 0.5 * x as f32 / fw + 0.5 * y as f32 / fh;
                let (tone, a1) = if dark {
                    ([255.0; 3], 0.22 - 0.17 * t)
                } else {
                    ([12.0, 26.0, 51.0], 0.10 + 0.10 * t)
                };
                let base = if dark { 0.14 } else { 0.95 };
                let a1 = a1 * ring;
                let a2 = base * (1.0 - 0.8 * x as f32 / fw) * (1.0 - y as f32 / fh) * spec;
                let keep = (((1.0 - a1) * (1.0 - a2)) * 256.0).round() as u16;
                // Headroom keeps the sum below 255 even for a white destination.
                let room = 255 - ((255 * u32::from(keep) + 128) >> 8);
                let [r, g, b] =
                    tone.map(|c| ((c * a1 * (1.0 - a2) + 255.0 * a2).round() as u32).min(room));
                let add = r << 16 | g << 8 | b;
                if keep < 256 || add != 0 {
                    pixels.push(RimPx { x, keep, add });
                }
            }
            if pixels.len() > before {
                rows.push((y, pixels.len()));
            }
        }
        Self { rows, pixels }
    }

    fn paint(&self, canvas: &mut Surface<'_>, rect: Px, clip: Px) {
        let clip = clip.intersect(canvas.bounds());
        let inside = rect.intersect(clip) == rect;
        let mut start = 0;
        for &(dy, end) in &self.rows {
            let (run, y) = (&self.pixels[start..end], rect.top + dy);
            start = end;
            if y < clip.top || y >= clip.bottom {
                continue;
            }
            let row = canvas.row(y);
            for p in run {
                let x = rect.left + p.x;
                if !inside && (x < clip.left || x >= clip.right) {
                    continue;
                }
                let dst = &mut row[x as usize];
                let keep = u32::from(p.keep);
                let rb = (((*dst & 0xff00ff) * keep + 0x80_0080) >> 8) & 0xff00ff;
                let g = (((*dst & 0xff00) * keep + 0x8000) >> 8) & 0xff00;
                *dst = (rb + (p.add & 0xff00ff)) | (g + (p.add & 0xff00));
            }
        }
    }
}

// Blends black over `row` with alpha `a` (0..=255), two packed multiplies per pixel.
fn darken(row: &mut [u32], a: u32) {
    let keep = 256 - a;
    for p in row {
        let rb = (((*p & 0xff00ff) * keep + 0x80_0080) >> 8) & 0xff00ff;
        let g = (((*p & 0xff00) * keep + 0x8000) >> 8) & 0xff00;
        *p = rb | g;
    }
}

// One mirrored quadrant of a nine-slice alpha bitmap, measured from the centre
// of a corner circle. Straight edges reuse the first column.
struct Shadow {
    radius: i32,
    size: i32,
    mask: Vec<u8>,
}
impl Shadow {
    fn new(radius: i32, spread: i32, peak: u8) -> Self {
        let size = radius + spread + 1;
        let mut mask = Vec::with_capacity((size * size) as usize);
        for y in 0..size {
            for x in 0..size {
                let d = ((x * x + y * y) as f32).sqrt() - radius as f32;
                let a = (0.5 - 0.5 * d / spread as f32).clamp(0.0, 1.0);
                mask.push((f32::from(peak) * a * a * (3.0 - 2.0 * a)).round() as u8);
            }
        }
        Self { radius, size, mask }
    }

    // Paints only outside the opaque core of the shape: nothing is written
    // between the straight edges for rows that the shape itself covers.
    fn paint(&self, canvas: &mut Surface<'_>, rect: Px, clip: Px, offset: i32) {
        let clip = clip.intersect(canvas.bounds());
        let reach = self.size - 1;
        let (cx0, cx1) = (rect.left + self.radius, rect.right - 1 - self.radius);
        let cy0 = rect.top + offset + self.radius;
        let cy1 = rect.bottom - 1 + offset - self.radius;
        for y in (cy0 - reach).max(clip.top)..=(cy1 + reach).min(clip.bottom - 1) {
            let dy = (cy0 - y).max(y - cy1).max(0);
            let mask = &self.mask[(dy * self.size) as usize..][..self.size as usize];
            let shape_dy = (y - rect.top).min(rect.bottom - 1 - y);
            let in_rows = shape_dy >= 0;
            let covered = in_rows && shape_dy >= self.radius;
            let row = canvas.row(y);
            if !in_rows && mask[0] > 1 {
                let span = cx0.max(clip.left)..(cx1 + 1).min(clip.right);
                if span.start < span.end {
                    darken(
                        &mut row[span.start as usize..span.end as usize],
                        u32::from(mask[0]),
                    );
                }
            }
            let left_end = if covered { rect.left } else { cx0 };
            let right_start = if covered { rect.right } else { cx1 + 1 };
            for x in (cx0 - reach).max(clip.left)..left_end.min(clip.right) {
                let a = mask[(cx0 - x) as usize];
                if a != 0 {
                    darken(&mut row[x as usize..=x as usize], u32::from(a));
                }
            }
            for x in right_start.max(clip.left)..(cx1 + reach + 1).min(clip.right) {
                let a = mask[(x - cx1) as usize];
                if a != 0 {
                    darken(&mut row[x as usize..=x as usize], u32::from(a));
                }
            }
        }
    }
}

// Averages 4 x 4 tiles, repeating edge pixels for partial tiles.
fn downsample(surface: &Surface<'_>, a: Px, out: &mut Vec<u32>) -> (usize, usize) {
    const RB: u32 = 0xff00ff;
    const G: u32 = 0xff00;
    let (aw, ah) = ((a.right - a.left) as usize, (a.bottom - a.top) as usize);
    let (w, h) = (aw.div_ceil(4), ah.div_ceil(4));
    out.clear();
    out.resize(w * h, 0);
    let line = |y: i32| {
        let index = if surface.bottom_up {
            surface.height - 1 - y
        } else {
            y
        } as usize;
        let start = index * surface.stride + a.left as usize;
        &surface.pixels[start..start + aw]
    };
    let pack = |rb: u32, g: u32| (((rb + 0x80008) >> 4) & RB) | (((g + 0x800) >> 4) & G);
    for (j, dst) in out.chunks_exact_mut(w).enumerate() {
        let y = a.top + 4 * j as i32;
        let last = a.bottom - 1;
        let rows = [
            line(y),
            line((y + 1).min(last)),
            line((y + 2).min(last)),
            line((y + 3).min(last)),
        ];
        let full = aw / 4;
        let tiles = rows[0]
            .as_chunks::<4>()
            .0
            .iter()
            .zip(rows[1].as_chunks::<4>().0)
            .zip(rows[2].as_chunks::<4>().0)
            .zip(rows[3].as_chunks::<4>().0);
        for (d, (((r0, r1), r2), r3)) in dst.iter_mut().zip(tiles) {
            let mut rb = 0;
            let mut g = 0;
            for p in [
                r0[0], r0[1], r0[2], r0[3], r1[0], r1[1], r1[2], r1[3], r2[0], r2[1], r2[2], r2[3],
                r3[0], r3[1], r3[2], r3[3],
            ] {
                rb += p & RB;
                g += p & G;
            }
            *d = pack(rb, g);
        }
        if full < w {
            let (mut rb, mut g) = (0, 0);
            for row in rows {
                for k in 0..4 {
                    let p = row[(full * 4 + k).min(aw - 1)];
                    rb += p & RB;
                    g += p & G;
                }
            }
            dst[full] = pack(rb, g);
        }
    }
    (w, h)
}

// Three 21-bit lanes (r, g, b) in a u64: a running box sum of up to 21 taps
// never carries between lanes, and a fixed-point reciprocal divides all at once.
const LANES: u64 = 1 | 1 << 21 | 1 << 42;
const LANE_MASK: u64 = LANES * 0xff;

fn widen(p: u32) -> u64 {
    u64::from((p >> 16) & 0xff) | u64::from((p >> 8) & 0xff) << 21 | u64::from(p & 0xff) << 42
}

fn narrow(v: u64) -> u32 {
    ((v & 0xff) as u32) << 16 | (((v >> 21) & 0xff) as u32) << 8 | ((v >> 42) & 0xff) as u32
}

// One box pass over the rows of `src` (h rows of w), written transposed into
// `dst` (w rows of h). Two passes restore the orientation. Edges replicate.
fn box_pass(src: &[u64], dst: &mut [u64], w: usize, h: usize, r: usize) {
    let n = 2 * r + 1;
    let reciprocal = (4096 + n as u64 / 2) / n as u64;
    for (y, row) in src.chunks_exact(w).enumerate() {
        let mut sum = 0_u64;
        for i in 0..=2 * r {
            sum += row[i.saturating_sub(r).min(w - 1)];
        }
        for x in 0..w {
            dst[x * h + y] = ((sum * reciprocal + (LANES << 11)) >> 12) & LANE_MASK;
            sum = sum + row[(x + r + 1).min(w - 1)] - row[x.saturating_sub(r)];
        }
    }
}

impl Layer {
    // Blur, boost saturation, bake the tint and expand vertically.
    fn build(
        &mut self,
        s: &mut Scratch,
        theme: Theme,
        (rect, vis, area): (Px, Px, Px),
        (gw, gh): (usize, usize),
        rq: usize,
    ) {
        {
            s.wide.clear();
            s.wide.extend(s.capture.iter().map(|&p| widen(p)));
            s.swap.clear();
            s.swap.resize(gw * gh, 0);
            for _ in 0..3 {
                box_pass(&s.wide, &mut s.swap, gw, gh, rq);
                box_pass(&s.swap, &mut s.wide, gh, gw, rq);
            }
        }
        // Texel columns are padded by one texel per side, rows are clamped.
        let first = (vis.left - area.left + 2) / 4;
        let last = (vis.right - 1 - area.left + 2) / 4;
        let (ia, tw) = (first - 1, (last - first + 2) as usize);
        let top = ((vis.top - area.top + 2) / 4 - 1).clamp(0, gh as i32 - 1) as usize;
        let bottom = ((vis.bottom - 1 - area.top + 2) / 4).clamp(0, gh as i32 - 1) as usize;
        let th = bottom - top + 1;
        s.texels.clear();
        let mut worst = (if theme.dark { 0 } else { u32::MAX }, 0);
        for j in top..=bottom {
            let row = &s.wide[j * gw..(j + 1) * gw];
            for t in 0..tw as i32 {
                let (r, g, b) = {
                    let p = narrow(row[(ia + t).clamp(0, gw as i32 - 1) as usize]);
                    (p >> 16 & 0xff, p >> 8 & 0xff, p & 0xff)
                };
                let gray = ((r + 2 * g + b) / 4) as i32;
                let [r, g, b] =
                    [r, g, b].map(|v| (v as i32 + (v as i32 - gray)).clamp(0, 255) as u32);
                let luma = r + 2 * g + b;
                let p = r << 16 | g << 8 | b;
                if (theme.dark && luma >= worst.0) || (!theme.dark && luma <= worst.0) {
                    worst = (luma, p);
                }
                s.texels.push(p);
            }
        }
        let alpha = (255.0 * tint_alpha(theme, Color::rgb(worst.1))).ceil() as u32;
        let sheen = if theme.dark { 6.0 } else { 10.0 };
        let height = (rect.bottom - rect.top).max(1) as f32;
        for (jj, row) in s.texels.chunks_exact_mut(tw).enumerate() {
            let centre = (area.top + 4 * (top + jj) as i32 + 2 - rect.top) as f32;
            let white = (sheen * (1.0 - (centre / height).clamp(0.0, 1.0))).round() as u32;
            for p in row {
                *p = blend(*p, pixel(theme.surface), alpha);
                if white > 0 {
                    *p = blend(*p, 0xffffff, white);
                }
            }
        }
        let rows = (vis.bottom - vis.top) as usize;
        self.texels = tw;
        self.rows.clear();
        self.rows.resize(rows * tw, 0);
        for (ry, dst) in self.rows.chunks_exact_mut(tw).enumerate() {
            let p = vis.top - area.top + ry as i32 + 2;
            let (above, below) = (
                (p / 4 - 1).clamp(0, gh as i32 - 1),
                (p / 4).clamp(0, gh as i32 - 1),
            );
            let (a, b) = (above as usize - top, below as usize - top);
            debug_assert!(a < th && b < th);
            let weight = (1 + 2 * (p % 4)) as u32;
            let (ra, rb) = (
                &s.texels[a * tw..(a + 1) * tw],
                &s.texels[b * tw..(b + 1) * tw],
            );
            for ((d, &x), &y) in dst.iter_mut().zip(ra).zip(rb) {
                *d = lerp(x, y, weight);
            }
        }
    }

    // Expands each texel row 4x horizontally and writes it into the shape,
    // blending the corner pixels with what was already there.
    fn composite(
        &self,
        surface: &mut Surface<'_>,
        buf: &mut Vec<u32>,
        (rect, vis, area): (Px, Px, Px),
        r: i32,
        quad: &[u8],
    ) {
        let tw = self.texels;
        buf.clear();
        buf.resize(4 * (tw - 1), 0);
        let skip = ((vis.left - area.left + 2) % 4) as usize;
        let width = (vis.right - vis.left) as usize;
        for (ry, texels) in self.rows.chunks_exact(tw).enumerate() {
            expand(texels, buf);
            let span = &buf[skip..skip + width];
            let y = vis.top + ry as i32;
            let dy = (y - rect.top).min(rect.bottom - 1 - y);
            let row = &mut surface.row(y)[vis.left as usize..vis.right as usize];
            if dy >= r {
                row.copy_from_slice(span);
                continue;
            }
            let left_end = (rect.left + r).clamp(vis.left, vis.right);
            let right_start = (rect.right - r).clamp(left_end, vis.right);
            for x in vis.left..left_end {
                let i = (x - vis.left) as usize;
                let cover = quad[(dy * r + x - rect.left) as usize];
                row[i] = blend(row[i], span[i], u32::from(cover));
            }
            let (a, b) = (
                (left_end - vis.left) as usize,
                (right_start - vis.left) as usize,
            );
            row[a..b].copy_from_slice(&span[a..b]);
            for x in right_start..vis.right {
                let i = (x - vis.left) as usize;
                let cover = quad[(dy * r + rect.right - 1 - x) as usize];
                row[i] = blend(row[i], span[i], u32::from(cover));
            }
        }
    }
}

// Fixed point, 1/8-pixel interpolation of packed RGB.
fn lerp(a: u32, b: u32, t: u32) -> u32 {
    let rb = (a & 0xff00ff) * (8 - t) + (b & 0xff00ff) * t + 0x40004;
    let g = (a & 0xff00) * (8 - t) + (b & 0xff00) * t + 0x400;
    ((rb >> 3) & 0xff00ff) | ((g >> 3) & 0xff00)
}

// Each pair of neighbouring texels yields 4 pixels with weights 7/1, 5/3, 3/5
// and 1/7 (in eighths), by incremental packed additions. The wrapping step is
// exact because every true lane value is non-negative and below 2^16.
fn expand(texels: &[u32], out: &mut [u32]) {
    for (pair, dst) in texels.windows(2).zip(out.as_chunks_mut::<4>().0) {
        let (a, b) = (pair[0], pair[1]);
        let (a_rb, b_rb, a_g, b_g) = (a & 0xff00ff, b & 0xff00ff, a & 0xff00, b & 0xff00);
        let mut rb = a_rb * 7 + b_rb + 0x40004;
        let mut g = a_g * 7 + b_g + 0x400;
        let step_rb = b_rb.wrapping_sub(a_rb).wrapping_mul(2);
        let step_g = b_g.wrapping_sub(a_g).wrapping_mul(2);
        for px in dst {
            *px = ((rb >> 3) & 0xff00ff) | ((g >> 3) & 0xff00);
            rb = rb.wrapping_add(step_rb);
            g = g.wrapping_add(step_g);
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    fn theme(dark: bool, transparent: bool) -> Theme {
        Theme::build(dark, Color::rgb(0x0067c0), transparent, None)
    }

    fn surface(pixels: &mut [u32], width: i32, height: i32) -> Surface<'_> {
        Surface {
            pixels,
            width,
            height,
            stride: width as usize,
            bottom_up: false,
        }
    }

    #[test]
    fn contrast_on_opposite_backdrops() {
        for dark in [false, true] {
            let theme = theme(dark, true);
            for v in (0..=255).step_by(5) {
                let worst = Color::rgb(v * 0x010101);
                let bg = worst.mix(theme.surface, tint_alpha(theme, worst));
                assert!(theme.secondary.contrast(bg) >= 4.5 && theme.text.contrast(bg) >= 4.5);
            }
        }
    }

    #[test]
    fn opaque_fallback_is_solid() {
        let (w, h) = (120, 60);
        let mut pixels = vec![0x336699; (w * h) as usize];
        let mut surface = surface(&mut pixels, w, h);
        let theme = theme(false, false);
        let bounds = surface.bounds();
        let mut material = Material::new(w, h, theme);
        let rect = Px {
            left: 10,
            top: 10,
            right: 110,
            bottom: 50,
        };
        material.draw(&mut surface, rect, bounds, 12, Dpi::new(96), true);
        assert_eq!(surface.row(30)[60], pixel(theme.surface));
    }

    #[test]
    fn high_contrast_uses_a_solid_background_and_single_border() {
        let [bg, fg, accent] = [0x101010, 0xffff00, 0x00ff00].map(Color::rgb);
        let theme = Theme::build(false, Color::rgb(0x0067c0), true, Some([bg, fg, accent]));
        let mut pixels = vec![0; 128 * 64];
        let mut surface = surface(&mut pixels, 128, 64);
        let bounds = surface.bounds();
        let mut material = Material::new(128, 64, theme);
        material.restore(&mut surface, bounds);
        material.draw(
            &mut surface,
            Px {
                left: 12,
                top: 12,
                right: 116,
                bottom: 52,
            },
            bounds,
            20,
            Dpi::new(96),
            true,
        );
        assert_eq!(surface.row(11)[64], pixel(bg));
        assert_eq!(surface.row(12)[64], pixel(fg));
        assert_eq!(surface.row(13)[64], pixel(bg));
        assert_eq!(surface.row(30)[64], pixel(bg));
    }

    #[test]
    fn corner_cutouts_restore_the_ambient() {
        let (w, h) = (200, 100);
        let mut pixels = vec![0x336699; (w * h) as usize];
        let mut image = surface(&mut pixels, w, h);
        let bounds = image.bounds();
        let rect = Px {
            left: 20,
            top: 10,
            right: 180,
            bottom: 70,
        };
        let mut material = Material::new(w, h, theme(false, true));
        material.draw(&mut image, rect, bounds, 20, Dpi::new(96), true);
        for (x, y) in [(20, 10), (179, 10), (20, 69), (179, 69)] {
            assert!(image.row(y)[x] >> 16 > 0x33);
        }
    }

    #[test]
    fn blur_preserves_constant_edges_and_single_pixel_strips() {
        for (w, h) in [(1, 1), (3, 1), (7, 9)] {
            let input = vec![widen(0xb19d20); w * h];
            let mut out = vec![0; w * h];
            box_pass(&input, &mut out, w, h, 4);
            assert_eq!(input, out);
        }
    }

    #[test]
    fn blur_of_a_step_stays_monotonic_without_overshoot() {
        let w = 40;
        let mut input: Vec<u64> = (0..w)
            .map(|x| widen(if x < 20 { 0x102030 } else { 0xe0d0c0 }))
            .collect();
        let mut tmp = vec![0; w];
        for _ in 0..3 {
            box_pass(&input, &mut tmp, w, 1, 4);
            box_pass(&tmp, &mut input, 1, w, 4);
        }
        let reds: Vec<u32> = input.iter().map(|&v| narrow(v) >> 16).collect();
        assert!(reds.windows(2).all(|p| p[0] <= p[1]));
        assert_eq!((reds[0], reds[w - 1]), (0x10, 0xe0));
    }

    #[test]
    fn constant_source_composites_to_a_constant() {
        for tw in [2, 3, 9] {
            let texels = vec![0x3a7bd5; tw];
            let mut out = vec![0; 4 * (tw - 1)];
            expand(&texels, &mut out);
            assert!(out.iter().all(|&p| p == 0x3a7bd5));
        }
        let (a, b) = (0x000000, 0xffffff);
        let mut out = [0; 4];
        expand(&[a, b], &mut out);
        assert_eq!(out, [0x202020, 0x606060, 0x9f9f9f, 0xdfdfdf]);
    }

    #[test]
    fn corner_coverage_is_symmetric() {
        assert_eq!(coverage(0, 0, 6), 0);
        assert_eq!(coverage(0, 6, 6), 255);
        assert!((1..255).contains(&coverage(1, 1, 6)));
        assert_eq!(coverage(2, 1, 6), coverage(1, 2, 6));
    }

    #[test]
    fn clipped_glass_keeps_a_straight_edge_at_the_clip() {
        let (w, h) = (200, 100);
        let mut pixels = vec![0x336699; (w * h) as usize];
        let mut surface = surface(&mut pixels, w, h);
        let mut material = Material::new(w, h, theme(false, true));
        let rect = Px {
            left: 20,
            top: 10,
            right: 180,
            bottom: 70,
        };
        let clip = Px {
            left: 0,
            top: 0,
            right: w,
            bottom: 40,
        };
        material.draw(&mut surface, rect, clip, 20, Dpi::new(96), true);
        // Row 39 is above the lower corner arcs: the glass reaches its left edge.
        assert_ne!(pixels[(39 * w + 21) as usize], 0x336699);
        assert_ne!(pixels[(39 * w + 178) as usize], 0x336699);
        // Nothing is written below the clip.
        assert!(
            pixels[(40 * w) as usize..(41 * w) as usize]
                .iter()
                .all(|&p| p == 0x336699)
        );
    }

    #[test]
    fn shadow_mask_stays_inside_its_bounds() {
        let shadow = Shadow::new(20, 12, 77);
        assert_eq!(shadow.mask.len(), (shadow.size * shadow.size) as usize);
        assert!(shadow.mask.iter().all(|&a| a <= 77));
        assert_eq!(shadow.mask[0], 77);
        assert_eq!(*shadow.mask.last().unwrap(), 0);
        // Painting near and across the canvas edges neither panics nor leaves the clip.
        let (w, h) = (90, 70);
        for (left, top) in [(-30, -20), (10, 10), (60, 40), (80, 60)] {
            let mut pixels = vec![0xffffff; (w * h) as usize];
            let mut surface = surface(&mut pixels, w, h);
            let rect = Px {
                left,
                top,
                right: left + 70,
                bottom: top + 50,
            };
            let clip = Px {
                left: 5,
                top: 5,
                right: 85,
                bottom: 65,
            };
            shadow.paint(&mut surface, rect, clip, 4);
            for (i, &p) in pixels.iter().enumerate() {
                let (x, y) = (i as i32 % w, i as i32 / w);
                let inside = x >= clip.left && x < clip.right && y >= clip.top && y < clip.bottom;
                assert!(inside || p == 0xffffff);
            }
        }
    }
}
