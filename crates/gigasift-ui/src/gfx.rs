use crate::{
    metrics::{self as m, Dpi, Rect},
    theme::{Color, Theme},
};
use gigasift_app::{duplicates::Picture, map::FileKind};
use std::{
    collections::HashMap,
    ffi::c_void,
    panic::{AssertUnwindSafe, catch_unwind},
    ptr::NonNull,
};
use windows::Win32::{
    Foundation::{COLORREF, E_FAIL, HWND},
    Graphics::{
        DirectWrite::*,
        Gdi::{
            BitBlt, DIBSECTION, GdiFlush, GetCurrentObject, GetDC, GetObjectW, HDC, OBJ_BITMAP,
            ReleaseDC, SRCCOPY, SetPixelV,
        },
    },
};
use windows_core::{BOOL, IUnknown, IUnknownImpl, Ref, Result, implement, w};

mod glass;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct PixelRect {
    pub(crate) left: i32,
    pub(crate) top: i32,
    pub(crate) right: i32,
    pub(crate) bottom: i32,
}

impl PixelRect {
    fn intersect(self, other: Self) -> Self {
        Self {
            left: self.left.max(other.left),
            top: self.top.max(other.top),
            right: self.right.min(other.right),
            bottom: self.bottom.min(other.bottom),
        }
    }

    pub(crate) fn is_empty(self) -> bool {
        self.right <= self.left || self.bottom <= self.top
    }
}
const INK_MARGIN_X: i32 = 2;

/// Pixels a text draw can touch: the layout box at (`left`, `top`) DIPs, sized `width` x `height`,
/// grown by its ink `overhang` and a small antialias margin, scaled to pixels.
fn ink_reach(
    left: f32,
    top: f32,
    width: f32,
    height: f32,
    overhang: DWRITE_OVERHANG_METRICS,
    scale: f32,
) -> PixelRect {
    PixelRect {
        left: ((left - overhang.left) * scale).floor() as i32 - INK_MARGIN_X,
        top: ((top - overhang.top) * scale).floor() as i32 - 1,
        right: ((left + width + overhang.right) * scale).ceil() as i32 + INK_MARGIN_X,
        bottom: ((top + height + overhang.bottom) * scale).ceil() as i32 + 1,
    }
}

/// The parts of `reach` outside `clip` as four disjoint rectangles (top, bottom, left, right;
/// empty ones included), so only those pixels need saving around a draw that may overflow.
fn outside_strips(reach: PixelRect, clip: PixelRect) -> [PixelRect; 4] {
    let none = PixelRect {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    if reach.is_empty() {
        return [none; 4];
    }
    let inside = reach.intersect(clip);
    if inside.is_empty() {
        return [reach, none, none, none];
    }
    [
        PixelRect {
            bottom: inside.top,
            ..reach
        },
        PixelRect {
            top: inside.bottom,
            ..reach
        },
        PixelRect {
            right: inside.left,
            top: inside.top,
            bottom: inside.bottom,
            ..reach
        },
        PixelRect {
            left: inside.right,
            top: inside.top,
            bottom: inside.bottom,
            ..reach
        },
    ]
}
struct Dib {
    target: IDWriteBitmapRenderTarget,
    dc: HDC,
    bits: NonNull<u32>,
    stride: usize,
    len: usize,
    width: i32,
    height: i32,
    bottom_up: bool,
}

impl Dib {
    fn new(
        factory: &IDWriteFactory,
        reference: Option<HDC>,
        (w, h): (u32, u32),
        dpi: Dpi,
    ) -> Result<Self> {
        // SAFETY: The factory and any reference DC are live. The target owns its DC and DIB.
        let (target, dc) = unsafe {
            let target =
                factory
                    .GetGdiInterop()?
                    .CreateBitmapRenderTarget(reference, w.max(1), h.max(1))?;
            target.SetPixelsPerDip(dpi.scale())?;
            let dc = target.GetMemoryDC();
            (target, dc)
        };

        let mut section = DIBSECTION::default();
        // SAFETY: The DC holds the target's DIB and the output buffer is writable.
        let copied = unsafe {
            GetObjectW(
                GetCurrentObject(dc, OBJ_BITMAP),
                size_of::<DIBSECTION>() as i32,
                Some((&raw mut section).cast()),
            )
        };
        let bm = section.dsBm;
        if copied as usize != size_of::<DIBSECTION>()
            || bm.bmBitsPixel != 32
            || bm.bmPlanes != 1
            || bm.bmWidth <= 0
            || bm.bmHeight <= 0
            || bm.bmWidthBytes <= 0
            || bm.bmWidthBytes % 4 != 0
        {
            return Err(E_FAIL.into());
        }
        let bits = NonNull::<u32>::new(bm.bmBits.cast()).ok_or(E_FAIL)?;
        let stride = bm.bmWidthBytes as usize / 4;
        let len = stride.checked_mul(bm.bmHeight as usize).ok_or(E_FAIL)?;
        if stride < bm.bmWidth as usize
            || len > isize::MAX as usize / 4
            || !bits.as_ptr().is_aligned()
        {
            return Err(E_FAIL.into());
        }

        // Probe GDI's top-left pixel to detect DIB orientation.
        const PROBE: u32 = 0x0003_0201;
        // SAFETY: The DIB has len pixels in writable storage and (0, 0) fits.
        let bottom_up = unsafe {
            bits.as_ptr().write_bytes(0, len);
            if !SetPixelV(dc, 0, 0, COLORREF(0x0001_0203)).as_bool() || !GdiFlush().as_bool() {
                return Err(E_FAIL.into());
            }
            if bits.as_ptr().read() & 0x00ff_ffff == PROBE {
                false
            } else if bits.as_ptr().add(len - stride).read() & 0x00ff_ffff == PROBE {
                true
            } else {
                return Err(E_FAIL.into());
            }
        };
        Ok(Self {
            target,
            dc,
            bits,
            stride,
            len,
            width: bm.bmWidth,
            height: bm.bmHeight,
            bottom_up,
        })
    }

    fn bounds(&self) -> PixelRect {
        PixelRect {
            right: self.width,
            bottom: self.height,
            ..PixelRect::default()
        }
    }

    fn surface(&mut self) -> Surface<'_> {
        // SAFETY: The target owns these initialized pixels. This borrow excludes any draw
        // or replacement of the DIB, and GDI work is flushed before CPU access.
        let pixels = unsafe { std::slice::from_raw_parts_mut(self.bits.as_ptr(), self.len) };
        Surface {
            pixels,
            stride: self.stride,
            width: self.width,
            height: self.height,
            bottom_up: self.bottom_up,
        }
    }
}

struct Surface<'a> {
    pixels: &'a mut [u32],
    stride: usize,
    width: i32,
    height: i32,
    bottom_up: bool,
}

impl Surface<'_> {
    fn bounds(&self) -> PixelRect {
        PixelRect {
            right: self.width,
            bottom: self.height,
            ..PixelRect::default()
        }
    }

    fn row(&mut self, y: i32) -> &mut [u32] {
        assert!((0..self.height).contains(&y));
        let index = if self.bottom_up {
            self.height - 1 - y
        } else {
            y
        };
        let start = index as usize * self.stride;
        &mut self.pixels[start..start + self.width as usize]
    }

    fn copy_out(&mut self, area: PixelRect, out: &mut Vec<u32>) {
        for y in area.top..area.bottom {
            out.extend_from_slice(&self.row(y)[area.left as usize..area.right as usize]);
        }
    }

    fn copy_back(&mut self, area: PixelRect, saved: &[u32]) -> usize {
        let width = (area.right - area.left) as usize;
        for (index, y) in (area.top..area.bottom).enumerate() {
            self.row(y)[area.left as usize..area.right as usize]
                .copy_from_slice(&saved[index * width..(index + 1) * width]);
        }
        width * (area.bottom - area.top) as usize
    }

    fn fill_span(&mut self, y: i32, x0: i32, x1: i32, color: u32) {
        if x0 < x1 {
            self.row(y)[x0 as usize..x1 as usize].fill(color);
        }
    }

    #[cfg(test)]
    fn fill(&mut self, value: u32) {
        self.pixels.fill(value);
    }
}

pub(crate) struct Graphics {
    dib: Dib,
    dpi: Dpi,
    text: Text,
    material: Option<(Theme, glass::Material)>,
}

impl Graphics {
    pub(crate) fn new(window: HWND, size: (u32, u32), dpi: Dpi) -> windows_core::Result<Self> {
        let text = Text::new()?;
        let dib = if window.0.is_null() {
            Dib::new(&text.factory, None, size, dpi)?
        } else {
            // SAFETY: The caller supplies its live HWND on the window thread.
            let dc = unsafe { GetDC(Some(window)) };
            if dc.0.is_null() {
                return Err(E_FAIL.into());
            }
            let dib = Dib::new(&text.factory, Some(dc), size, dpi);
            // SAFETY: This releases the reference DC acquired above on the same thread.
            unsafe { ReleaseDC(Some(window), dc) };
            dib?
        };
        Ok(Self {
            dib,
            dpi,
            text,
            material: None,
        })
    }

    pub(crate) fn resize(&mut self, size: (u32, u32), dpi: Dpi) -> windows_core::Result<()> {
        if (size.0.max(1), size.1.max(1)) != (self.dib.width as u32, self.dib.height as u32)
            || dpi != self.dpi
        {
            self.dib = Dib::new(&self.text.factory, Some(self.dib.dc), size, dpi)?;
            self.dpi = dpi;
            self.material = None;
        }
        Ok(())
    }

    pub(crate) fn present(
        &self,
        target: windows_sys::Win32::Graphics::Gdi::HDC,
        damaged: PixelRect,
    ) -> windows_core::Result<()> {
        let area = self.dib.bounds().intersect(damaged);
        if area.is_empty() {
            return Ok(());
        }
        // SAFETY: The paint DC is live, the DIB owns its DC, and the source fits the bitmap.
        let copied = unsafe {
            BitBlt(
                HDC(target),
                area.left,
                area.top,
                area.right - area.left,
                area.bottom - area.top,
                Some(self.dib.dc),
                area.left,
                area.top,
                SRCCOPY,
            )
        };
        flush_gdi()?;
        copied
    }

    pub(crate) fn begin(&mut self, theme: Theme) {
        let bounds = self.dib.bounds();
        if self
            .material
            .as_ref()
            .is_none_or(|(current, _)| *current != theme)
        {
            self.material = Some((
                theme,
                glass::Material::new(bounds.right, bounds.bottom, theme),
            ));
        }
        self.material
            .as_ref()
            .unwrap()
            .1
            .restore(&mut self.dib.surface(), bounds);
    }

    pub(crate) fn glass(&mut self, rect: Rect, radius: f32, shadow: bool) {
        let px = self.to_pixels(rect);
        let bounds = self.dib.bounds();
        self.material.as_mut().unwrap().1.draw(
            &mut self.dib.surface(),
            px,
            bounds,
            self.dpi.pixels(radius),
            self.dpi,
            shadow,
        );
    }

    pub(crate) fn fill(&mut self, rect: Rect, color: Color) {
        let area = self.to_pixels(rect).intersect(self.dib.bounds());
        if !area.is_empty() {
            let mut surface = self.dib.surface();
            for y in area.top..area.bottom {
                surface.fill_span(y, area.left, area.right, pixel(color));
            }
        }
    }

    pub(crate) fn round(&mut self, rect: Rect, radius: f32, color: Color) {
        let rect = self.to_pixels(rect);
        let crisp = self
            .material
            .as_ref()
            .is_some_and(|(theme, _)| theme.high_contrast);
        glass::solid(
            &mut self.dib.surface(),
            rect,
            self.dpi.pixels(radius),
            pixel(color),
            crisp,
        );
    }

    /// A tone over what is behind it: dark on a light theme, light on a dark one.
    pub(crate) fn tint(&mut self, rect: Rect, radius: f32, theme: Theme, strength: f32) {
        let rect = self.to_pixels(rect);
        let tone = Color::rgb(if theme.dark { 0xffffff } else { 0x000000 });
        glass::tint(
            &mut self.dib.surface(),
            rect,
            self.dpi.pixels(radius),
            pixel(tone),
            (255.0 * strength).round() as u32,
        );
    }

    /// The raised part of a track, over the one of several views that is shown.
    pub(crate) fn lens(&mut self, rect: Rect, theme: Theme) {
        let radius = rect.height() / 2.0;
        if theme.high_contrast {
            self.round(rect, radius, theme.text);
            self.round(rect.inset(2.0, 2.0), radius - 2.0, theme.surface);
        } else if theme.dark {
            self.tint(rect, radius, theme, 0.17);
        } else {
            self.tint(rect.inset(-1.0, -0.5), radius + 1.0, theme, 0.05);
            self.tint(rect.inset(0.0, -1.0), radius, theme, 0.08);
            self.round(rect, radius, theme.surface);
        }
    }

    /// A sign of the system's own icon font. Nothing is drawn where there is none.
    pub(crate) fn icon(&mut self, icon: Icon, rect: Rect, color: Color) -> Result<()> {
        if !self.text.icons {
            return Ok(());
        }
        let style = match icon {
            Icon::Settings => TextStyle::Icon,
            _ => TextStyle::SmallIcon,
        };
        self.styled(icon.sign(), rect, style, color)
    }

    /// In the middle of `rect`, pixel by pixel.
    pub(crate) fn picture(&mut self, picture: &Picture, rect: Rect) {
        let room = self.to_pixels(rect);
        let (width, height) = (picture.width as i32, picture.height as i32);
        let left = room.left + (room.right - room.left - width) / 2;
        let top = room.top + (room.bottom - room.top - height) / 2;
        let all = PixelRect {
            left,
            top,
            right: left + width,
            bottom: top + height,
        };
        let area = all.intersect(room).intersect(self.dib.bounds());
        if area.is_empty() {
            return;
        }
        let mut surface = self.dib.surface();
        let rows = picture.pixels.chunks_exact(picture.width as usize * 4);
        for (row, y) in rows
            .zip(top..)
            .filter(|(_, y)| (area.top..area.bottom).contains(y))
        {
            let source = row
                .as_chunks::<4>()
                .0
                .iter()
                .skip((area.left - left) as usize);
            let target = &mut surface.row(y)[area.left as usize..area.right as usize];
            for (pixel, color) in target.iter_mut().zip(source) {
                let rest = 255 - u32::from(color[3]);
                let over = |shift: u32, color: u8| {
                    let behind = (*pixel >> shift & 0xff) * rest + 127;
                    (behind / 255 + u32::from(color)).min(255) << shift
                };
                *pixel = over(16, color[2]) | over(8, color[1]) | over(0, color[0]);
            }
        }
    }

    pub(crate) fn focus_ring(&mut self, rect: Rect, radius: f32, color: Color) {
        let rect = self.to_pixels(rect);
        glass::focus_ring(
            &mut self.dib.surface(),
            rect,
            self.dpi.pixels(radius),
            self.dpi.pixels(2.0),
            pixel(color),
        );
    }

    pub(crate) fn width(&mut self, text: &str) -> f32 {
        self.text.width(text)
    }

    pub(crate) fn text(&mut self, text: &str, rect: Rect, color: Color) -> Result<()> {
        self.styled(text, rect, TextStyle::Body, color)
    }

    pub(crate) fn styled(
        &mut self,
        text: &str,
        rect: Rect,
        style: TextStyle,
        color: Color,
    ) -> Result<()> {
        let clip = self.to_pixels(rect).intersect(self.dib.bounds());
        self.text
            .draw(&mut self.dib, self.dpi, text, (rect, clip), style, color)
    }

    #[cfg(test)]
    pub(crate) fn write_bmp(&mut self, out: &mut impl std::io::Write) -> std::io::Result<()> {
        let surface = &mut self.dib.surface();
        let bytes = (surface.width * surface.height * 4) as u32;
        out.write_all(b"BM")?;
        for value in [
            54 + bytes,
            0,
            54,
            40,
            surface.width as u32,
            (-surface.height) as u32,
            0x0020_0001,
            0,
            bytes,
            0,
            0,
            0,
            0,
        ] {
            out.write_all(&value.to_le_bytes())?;
        }
        let mut row = Vec::with_capacity(surface.width as usize * 4);
        for y in 0..surface.height {
            row.clear();
            for pixel in surface.row(y) {
                row.extend_from_slice(&pixel.to_le_bytes());
            }
            out.write_all(&row)?;
        }
        Ok(())
    }

    fn to_pixels(&self, rect: Rect) -> PixelRect {
        PixelRect {
            left: self.dpi.pixels(rect.left),
            top: self.dpi.pixels(rect.top),
            right: self.dpi.pixels(rect.right),
            bottom: self.dpi.pixels(rect.bottom),
        }
    }
}

fn flush_gdi() -> Result<()> {
    // SAFETY: Flush only affects this thread's GDI batch.
    if unsafe { GdiFlush() }.as_bool() {
        Ok(())
    } else {
        Err(E_FAIL.into())
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum TextStyle {
    Body,
    Header,
    Center,
    Numeric,
    NumericHeader,
    Title,
    Icon,
    SmallIcon,
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Icon {
    Settings,
    Search,
    Drive,
    File(FileKind),
}

impl Icon {
    /// In both icon fonts.
    fn sign(self) -> &'static str {
        match self {
            Self::Settings => "\u{e713}",
            Self::Search => "\u{e721}",
            Self::Drive => "\u{eda2}",
            Self::File(FileKind::Video) => "\u{e714}",
            Self::File(FileKind::Image) => "\u{e8b9}",
            Self::File(FileKind::Audio) => "\u{e8d6}",
            Self::File(FileKind::Archive) => "\u{e7b8}",
            Self::File(FileKind::Program) => "\u{ecaa}",
            Self::File(FileKind::System) => "\u{e770}",
            Self::File(FileKind::Document | FileKind::Other) => "\u{e8a5}",
        }
    }
}

impl TextStyle {
    const ALL: [Self; 8] = [
        Self::Body,
        Self::Header,
        Self::Center,
        Self::Numeric,
        Self::NumericHeader,
        Self::Title,
        Self::Icon,
        Self::SmallIcon,
    ];

    fn numeric(self) -> bool {
        matches!(self, Self::Numeric | Self::NumericHeader)
    }

    fn format(
        self,
        factory: &IDWriteFactory,
        family: windows_core::PCWSTR,
        icons: windows_core::PCWSTR,
    ) -> Result<IDWriteTextFormat> {
        let icon = matches!(self, Self::Icon | Self::SmallIcon);
        let family = if icon { icons } else { family };
        let weight = match self {
            Self::Body | Self::Numeric | Self::Icon | Self::SmallIcon => DWRITE_FONT_WEIGHT_NORMAL,
            _ => DWRITE_FONT_WEIGHT_SEMI_BOLD,
        };
        let size = match self {
            Self::Title => 18.0,
            Self::Icon => 18.0,
            Self::SmallIcon => 14.0,
            Self::Center => m::TAB_TEXT,
            _ => m::BODY_TEXT,
        };
        let alignment = match self {
            Self::Numeric | Self::NumericHeader => DWRITE_TEXT_ALIGNMENT_TRAILING,
            Self::Center | Self::Icon | Self::SmallIcon => DWRITE_TEXT_ALIGNMENT_CENTER,
            _ => DWRITE_TEXT_ALIGNMENT_LEADING,
        };
        // SAFETY: The family name and locale are terminated and the factory owns the format.
        unsafe {
            let format = factory.CreateTextFormat(
                family,
                None,
                weight,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                size,
                w!(""),
            )?;
            format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            format.SetTextAlignment(alignment)?;
            format.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
            let ellipsis = factory.CreateEllipsisTrimmingSign(&format)?;
            format.SetTrimming(
                &DWRITE_TRIMMING {
                    granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                    ..Default::default()
                },
                &ellipsis,
            )?;
            Ok(format)
        }
    }
}

#[derive(Clone)]
struct Shaped {
    layout: IDWriteTextLayout,
    ink: DWRITE_OVERHANG_METRICS,
    width: f32,
}

type TextLayouts = HashMap<(u32, u32, TextStyle), HashMap<String, Shaped>>;

pub(crate) struct Text {
    factory: IDWriteFactory,
    formats: [IDWriteTextFormat; TextStyle::ALL.len()],
    params: IDWriteRenderingParams,
    tabular: IDWriteTypography,
    variable_font: bool,
    /// Whether there is a font with the signs of [`Icon`].
    icons: bool,
    layouts: TextLayouts,
    entries: usize,
    saved_ink: Vec<u32>,
}

pub(crate) fn ui_font_family(variable: bool) -> windows_core::PCWSTR {
    if variable {
        w!("Segoe UI Variable Text")
    } else {
        w!("Segoe UI")
    }
}

impl Text {
    pub(crate) fn new() -> Result<Self> {
        // SAFETY: DirectWrite owns all returned objects. Font names and locale are static.
        unsafe {
            let factory: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let mut fonts = None;
            factory.GetSystemFontCollection(&mut fonts, false)?;
            let has = |family| {
                let mut found = BOOL::default();
                if let Some(fonts) = &fonts {
                    fonts.FindFamilyName(family, &mut 0, &mut found)?;
                }
                Result::Ok(found.as_bool())
            };
            let variable_font = has(w!("Segoe UI Variable Text"))?;
            // Windows 11 has the first, Windows 10 the second.
            let (fluent, older) = (w!("Segoe Fluent Icons"), w!("Segoe MDL2 Assets"));
            let icon_family = if has(fluent)? { fluent } else { older };
            let icons = has(icon_family)?;
            let family = ui_font_family(variable_font);
            let [a, b, c, d, e, f, g, h] =
                TextStyle::ALL.map(|style| style.format(&factory, family, icon_family));
            let formats = [a?, b?, c?, d?, e?, f?, g?, h?];
            let params = factory.CreateRenderingParams()?;
            let tabular = factory.CreateTypography()?;
            tabular.AddFontFeature(DWRITE_FONT_FEATURE {
                nameTag: DWRITE_FONT_FEATURE_TAG_TABULAR_FIGURES,
                parameter: 1,
            })?;
            Ok(Self {
                factory,
                formats,
                params,
                tabular,
                variable_font,
                icons,
                layouts: HashMap::new(),
                entries: 0,
                saved_ink: Vec::new(),
            })
        }
    }

    pub(crate) fn variable_font(&self) -> bool {
        self.variable_font
    }

    pub(crate) fn width(&mut self, text: &str) -> f32 {
        self.styled_width(text, TextStyle::Body)
    }

    pub(crate) fn styled_width(&mut self, text: &str, style: TextStyle) -> f32 {
        self.shape(text, 65_536.0, 20.0, style)
            .map_or(f32::INFINITY, |shaped| shaped.width)
    }

    fn shape(&mut self, text: &str, width: f32, height: f32, style: TextStyle) -> Result<Shaped> {
        let key = (width.to_bits(), height.to_bits(), style);
        if let Some(shaped) = self.layouts.get(&key).and_then(|entries| entries.get(text)) {
            return Ok(shaped.clone());
        }
        let wide: Vec<_> = text.encode_utf16().collect();
        // SAFETY: DirectWrite copies the string. The typography range fits its UTF-16 length.
        let shaped = unsafe {
            let layout = self.factory.CreateTextLayout(
                &wide,
                &self.formats[style as usize],
                width,
                height,
            )?;
            if style.numeric() {
                layout.SetTypography(
                    &self.tabular,
                    DWRITE_TEXT_RANGE {
                        startPosition: 0,
                        length: wide.len() as u32,
                    },
                )?;
            }
            let mut metrics = DWRITE_TEXT_METRICS::default();
            layout.GetMetrics(&mut metrics)?;
            Shaped {
                ink: layout.GetOverhangMetrics()?,
                width: metrics.widthIncludingTrailingWhitespace,
                layout,
            }
        };
        // Keep enough layouts for several pages without retaining old scroll positions indefinitely.
        if self.entries == 2048 {
            self.layouts.clear();
            self.entries = 0;
        }
        self.layouts
            .entry(key)
            .or_default()
            .insert(text.to_owned(), shaped.clone());
        self.entries += 1;
        Ok(shaped)
    }

    fn draw(
        &mut self,
        dib: &mut Dib,
        dpi: Dpi,
        text: &str,
        (rect, clip): (Rect, PixelRect),
        style: TextStyle,
        color: Color,
    ) -> Result<()> {
        if text.is_empty() || clip.is_empty() || rect.width() < 1.0 || rect.height() < 1.0 {
            return Ok(());
        }
        let Shaped { layout, ink, .. } = self.shape(text, rect.width(), rect.height(), style)?;
        let reach = ink_reach(
            rect.left,
            rect.top,
            rect.width(),
            rect.height(),
            ink,
            dpi.scale(),
        )
        .intersect(dib.bounds());
        let strips = outside_strips(reach, clip);
        self.saved_ink.clear();
        // GDI clipping cannot contain DirectWrite glyphs. Save the overhanging pixels.
        for strip in strips.iter().copied().filter(|strip| !strip.is_empty()) {
            dib.surface().copy_out(strip, &mut self.saved_ink);
        }
        let painter: IDWriteTextRenderer = GlyphPainter {
            target: dib.target.clone(),
            params: self.params.clone(),
            scale: dpi.scale(),
            color: COLORREF(color.colorref()),
        }
        .into();
        // SAFETY: The renderer and target stay live for the synchronous draw.
        let drawn = unsafe { layout.Draw(None, &painter, rect.left, rect.top) };
        let flushed = flush_gdi();
        let mut pos = 0;
        for strip in strips.iter().copied().filter(|strip| !strip.is_empty()) {
            pos += dib.surface().copy_back(strip, &self.saved_ink[pos..]);
        }
        drawn.and(flushed)
    }
}

#[implement(IDWriteTextRenderer)]
struct GlyphPainter {
    target: IDWriteBitmapRenderTarget,
    params: IDWriteRenderingParams,
    scale: f32,
    color: COLORREF,
}

impl IDWritePixelSnapping_Impl for GlyphPainter_Impl {
    fn IsPixelSnappingDisabled(&self, _: *const c_void) -> Result<BOOL> {
        Ok(false.into())
    }

    fn GetCurrentTransform(&self, _: *const c_void, transform: *mut DWRITE_MATRIX) -> Result<()> {
        // SAFETY: DirectWrite passes a writable matrix for this callback.
        unsafe {
            *transform = DWRITE_MATRIX {
                m11: 1.0,
                m12: 0.0,
                m21: 0.0,
                m22: 1.0,
                dx: 0.0,
                dy: 0.0,
            };
        }
        Ok(())
    }

    fn GetPixelsPerDip(&self, _: *const c_void) -> Result<f32> {
        Ok(self.scale)
    }
}

impl IDWriteTextRenderer_Impl for GlyphPainter_Impl {
    fn DrawGlyphRun(
        &self,
        _: *const c_void,
        x: f32,
        y: f32,
        mode: DWRITE_MEASURING_MODE,
        run: *const DWRITE_GLYPH_RUN,
        _: *const DWRITE_GLYPH_RUN_DESCRIPTION,
        _: Ref<IUnknown>,
    ) -> Result<()> {
        callback_result(|| {
            // SAFETY: DirectWrite supplies a live glyph run for this callback.
            unsafe {
                self.target
                    .DrawGlyphRun(x, y, mode, run, &self.params, self.color, None)
            }
        })
    }

    fn DrawUnderline(
        &self,
        _: *const c_void,
        _: f32,
        _: f32,
        _: *const DWRITE_UNDERLINE,
        _: Ref<IUnknown>,
    ) -> Result<()> {
        Ok(())
    }

    fn DrawStrikethrough(
        &self,
        _: *const c_void,
        _: f32,
        _: f32,
        _: *const DWRITE_STRIKETHROUGH,
        _: Ref<IUnknown>,
    ) -> Result<()> {
        Ok(())
    }

    fn DrawInlineObject(
        &self,
        context: *const c_void,
        x: f32,
        y: f32,
        object: Ref<IDWriteInlineObject>,
        sideways: BOOL,
        right_to_left: BOOL,
        effect: Ref<IUnknown>,
    ) -> Result<()> {
        callback_result(|| {
            let renderer: IDWriteTextRenderer = self.to_interface();
            // SAFETY: The ellipsis, context and effect are valid for this synchronous draw.
            unsafe {
                object.ok()?.Draw(
                    Some(context),
                    &renderer,
                    x,
                    y,
                    sideways.as_bool(),
                    right_to_left.as_bool(),
                    effect.as_ref(),
                )
            }
        })
    }
}

fn callback_result(f: impl FnOnce() -> Result<()>) -> Result<()> {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or_else(|panic| {
        std::mem::forget(panic);
        Err(E_FAIL.into())
    })
}
fn pixel(color: Color) -> u32 {
    let [red, green, blue, _] = color.0.to_be_bytes();
    (u32::from(red) << 16) | (u32::from(green) << 8) | u32::from(blue)
}

#[inline]
fn unpack_rgb(color: u32) -> (u32, u32, u32) {
    ((color >> 16) & 0xff, (color >> 8) & 0xff, color & 0xff)
}

#[inline]
fn fast_blend(destination: u32, src_r: u32, src_g: u32, src_b: u32, alpha: u32) -> u32 {
    let inv = 255 - alpha;
    let dr = (destination >> 16) & 0xff;
    let dg = (destination >> 8) & 0xff;
    let db = destination & 0xff;
    let r = {
        let x = src_r * alpha + dr * inv + 128;
        (x + (x >> 8)) >> 8
    };
    let g = {
        let x = src_g * alpha + dg * inv + 128;
        (x + (x >> 8)) >> 8
    };
    let b = {
        let x = src_b * alpha + db * inv + 128;
        (x + (x >> 8)) >> 8
    };
    (r << 16) | (g << 8) | b
}

fn blend(destination: u32, source: u32, alpha: u32) -> u32 {
    let (sr, sg, sb) = unpack_rgb(source);
    fast_blend(destination, sr, sg, sb, alpha)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn button_focus_uses_a_rounded_accent_only_during_keyboard_navigation() {
        use crate::{
            chrome::{self, Layout},
            input::Focus,
            metrics::Point,
            model::Model,
        };
        use gigasift_app::text::Locale;

        let size = (950, 650);
        let dpi = Dpi::new(96);
        let mut frame = Graphics::new(HWND::default(), size, dpi).unwrap();
        let mut measure = Text::new().unwrap();
        let mut model = Model::new(Locale::En);
        let layout = Layout::new(size, dpi, &model, &mut measure);
        let button = layout.choose_folder.unwrap();
        let accent = Color::rgb(0x0067c0);
        for theme in [
            Theme::build(false, accent, true, None),
            Theme::build(
                true,
                accent,
                false,
                Some([0x000000, 0xffffff, 0xffff00].map(Color::rgb)),
            ),
        ] {
            let mut draw = |focus, keyboard| {
                model.focus = focus;
                model.keyboard_focus = keyboard;
                chrome::paint(
                    &mut frame,
                    &layout,
                    &model,
                    theme,
                    false,
                    Default::default(),
                )
                .unwrap();
                let mut pixels = frame.dib.surface();
                let points = [
                    Point {
                        x: button.left,
                        y: button.top,
                    },
                    Point {
                        x: (button.left + button.right) / 2.0,
                        y: button.top + 1.0,
                    },
                ];
                points.map(|p| pixels.row(dpi.pixels(p.y))[dpi.pixels(p.x) as usize])
            };
            let idle = draw(Focus::List, false);
            assert_eq!(draw(Focus::ChooseFolder, false), idle);
            let keyboard = draw(Focus::ChooseFolder, true);
            assert_eq!(keyboard[0], idle[0]);
            assert_eq!(keyboard[1], pixel(theme.accent));
        }
    }

    #[test]
    fn repeated_zero_size_resize_keeps_the_surface() {
        let dpi = Dpi::new(96);
        let mut frame = Graphics::new(HWND::default(), (0, 0), dpi).unwrap();
        frame.dib.surface().fill(0x0011_2233);
        frame.resize((0, 0), dpi).unwrap();
        assert_eq!(frame.dib.surface().row(0)[0], 0x0011_2233);
    }

    #[test]
    fn empty_frame_draws_chrome_at_design_metrics() {
        let dpi = Dpi::new(144);
        let mut frame = Graphics::new(HWND::default(), (960, 600), dpi).unwrap();
        let [bg, fg, accent] = [0x101010, 0xffff00, 0x00ff00].map(Color::rgb);
        let theme = Theme::build(false, accent, true, Some([bg, fg, accent]));
        let model = crate::model::Model::new(gigasift_app::text::Locale::En);
        let layout = crate::chrome::Layout::new((960, 600), dpi, &model, &mut Text::new().unwrap());
        crate::chrome::paint(
            &mut frame,
            &layout,
            &model,
            theme,
            false,
            Default::default(),
        )
        .unwrap();

        let mut pixels = frame.dib.surface();
        assert_eq!(pixels.row(9)[480], pixel(fg));
        assert_eq!(pixels.row(300)[480], pixel(bg));
        assert_eq!(pixels.row(552)[480], pixel(bg));
        assert_eq!(pixels.row(570)[480], pixel(bg));
    }

    #[test]
    fn glass_header_keeps_the_first_row_pixels() {
        use crate::{grid::GridLayout, model::Model};
        use gigasift_app::text::Locale;

        let dpi = Dpi::new(144);
        let mut frame = Graphics::new(HWND::default(), (960, 600), dpi).unwrap();
        let theme = Theme::build(true, Color::rgb(0x72b5ff), true, None);
        let grid = GridLayout::new(
            Rect::new(12.0, 60.0, 628.0, 380.0),
            dpi,
            Locale::En,
            &mut Text::new().unwrap(),
        );
        let mut model = Model::new(Locale::En);
        model.pages.scroll.total = 1;

        frame.begin(theme);
        grid.paint(&mut frame, &model, theme).unwrap();

        let row_color = pixel(theme.background.mix(theme.surface, 0.35));
        let y = dpi.pixels(grid.body.top) + 1;
        assert_eq!(frame.dib.surface().row(y)[480], row_color);
    }

    #[test]
    fn retained_paint_replays_the_damaged_pixels() {
        const SENTINEL: u32 = 0x0011_2233;
        const FRAME: u32 = 0x0044_5566;
        let mut frame = Graphics::new(HWND::default(), (16, 16), Dpi::new(144)).unwrap();
        frame.dib.surface().fill(FRAME);
        let mut output = Graphics::new(HWND::default(), (16, 16), Dpi::new(144))
            .unwrap()
            .dib;
        output.surface().fill(SENTINEL);

        frame
            .present(
                output.dc.0,
                PixelRect {
                    left: 2,
                    top: 3,
                    right: 5,
                    bottom: 7,
                },
            )
            .unwrap();

        let mut surface = output.surface();
        let mut copied = 0;
        for y in 0..16 {
            for (x, pixel) in surface.row(y).iter().copied().enumerate() {
                if (2..5).contains(&x) && (3..7).contains(&y) {
                    assert_eq!(pixel, FRAME);
                    copied += 1;
                } else {
                    assert_eq!(pixel, SENTINEL);
                }
            }
        }
        assert_eq!(copied, 12);
    }

    #[test]
    fn rows_follow_stride_and_orientation() {
        for bottom_up in [false, true] {
            let mut pixels = [1, 2, 99, 3, 4, 99];
            let mut surface = Surface {
                pixels: &mut pixels,
                stride: 3,
                width: 2,
                height: 2,
                bottom_up,
            };
            assert_eq!(surface.row(0), if bottom_up { &[3, 4] } else { &[1, 2] });
            surface.row(1)[1] = 5;
            assert_eq!(
                pixels,
                if bottom_up {
                    [1, 5, 99, 3, 4, 99]
                } else {
                    [1, 2, 99, 3, 5, 99]
                }
            );
        }
    }

    #[test]
    fn resized_dib_copies_from_its_new_rows() {
        let mut frame = Graphics::new(HWND::default(), (1, 1), Dpi::new(96)).unwrap();
        frame.resize((5, 3), Dpi::new(144)).unwrap();
        let mut surface = frame.dib.surface();
        assert_eq!((surface.width, surface.height), (5, 3));
        surface.fill(0x0011_2233);
        surface.row(2)[4] = 0x0033_2211;
        let mut output = Graphics::new(HWND::default(), (5, 3), Dpi::new(144))
            .unwrap()
            .dib;
        output.surface().fill(0);
        frame
            .present(
                output.dc.0,
                PixelRect {
                    left: 4,
                    top: 2,
                    right: 12,
                    bottom: 14,
                },
            )
            .unwrap();
        assert_eq!(output.surface().row(2)[4], 0x0033_2211);
        assert_eq!(output.surface().row(0)[0], 0);
    }

    #[test]
    fn blends_channels_by_alpha() {
        assert_eq!(blend(0x0000_0000, 0x00ff_ffff, 255), 0x00ff_ffff);
        assert_eq!(blend(0x00ff_ffff, 0x0000_0000, 0), 0x00ff_ffff);
        assert_eq!(blend(0x0000_0000, 0x00ff_8000, 128), 0x0080_4000);
        // Verify fast_blend matches exact integer rounding across full alpha range.
        for alpha in 0..=255 {
            for &(dst, src) in &[
                (0x0012_3456, 0x00fe_dcba),
                (0x00ff_ffff, 0x0000_0000),
                (0x0000_0000, 0x00ff_ffff),
            ] {
                let exact = {
                    let ch = |shift: u32| {
                        let (d, s) = ((dst >> shift) & 0xff, (src >> shift) & 0xff);
                        (s * alpha + d * (255 - alpha) + 127) / 255
                    };
                    (ch(16) << 16) | (ch(8) << 8) | ch(0)
                };
                assert_eq!(blend(dst, src, alpha), exact, "alpha={alpha}");
            }
        }
    }

    #[test]
    fn converts_rgba_colors_to_pixels() {
        assert_eq!(pixel(Color::rgb(0x12_34_56)), 0x0012_3456);
    }

    #[test]
    fn intersects_pixel_rectangles() {
        let a = PixelRect {
            left: 0,
            top: 0,
            right: 10,
            bottom: 10,
        };
        let b = PixelRect {
            left: 5,
            top: 8,
            right: 20,
            bottom: 20,
        };
        let both = a.intersect(b);
        assert_eq!(
            both,
            PixelRect {
                left: 5,
                top: 8,
                right: 10,
                bottom: 10
            }
        );
        assert!(!both.is_empty());
        assert!(
            a.intersect(PixelRect {
                left: 12,
                top: 0,
                right: 20,
                bottom: 5
            })
            .is_empty()
        );
    }

    #[test]
    fn ink_reach_grows_the_box_by_overhang_and_a_margin() {
        let overhang = DWRITE_OVERHANG_METRICS {
            left: 1.0,
            top: 2.0,
            right: 0.5,
            bottom: 0.0,
        };
        let reach = ink_reach(10.0, 20.0, 30.0, 8.0, overhang, 2.0);
        assert_eq!(
            reach,
            PixelRect {
                left: 16,
                top: 35,
                right: 83,
                bottom: 57,
            }
        );
        // No overhang: just the box plus the antialias pixel.
        let plain = ink_reach(
            10.0,
            20.0,
            30.0,
            8.0,
            DWRITE_OVERHANG_METRICS::default(),
            1.0,
        );
        assert_eq!(
            plain,
            PixelRect {
                left: 8,
                top: 19,
                right: 42,
                bottom: 29,
            }
        );
    }

    #[test]
    fn reach_inside_the_clip_needs_no_strips() {
        let clip = PixelRect {
            left: 0,
            top: 0,
            right: 100,
            bottom: 40,
        };
        let reach = ink_reach(
            10.0,
            10.0,
            30.0,
            10.0,
            DWRITE_OVERHANG_METRICS::default(),
            1.0,
        );
        assert!(outside_strips(reach, clip).iter().all(|s| s.is_empty()));
        let crossing = ink_reach(
            10.0,
            10.0,
            30.0,
            10.0,
            DWRITE_OVERHANG_METRICS::default(),
            1.0,
        );
        let tight = PixelRect { top: 12, ..clip };
        assert!(
            outside_strips(crossing, tight)
                .iter()
                .any(|s| !s.is_empty())
        );
    }

    #[test]
    fn outside_strips_cover_exactly_the_part_outside_the_clip() {
        let px = |left, top, right, bottom| PixelRect {
            left,
            top,
            right,
            bottom,
        };
        let covered = |reach: PixelRect, clip: PixelRect| -> Vec<(i32, i32)> {
            let mut points = Vec::new();
            for strip in outside_strips(reach, clip) {
                for y in strip.top..strip.bottom.max(strip.top) {
                    for x in strip.left..strip.right.max(strip.left) {
                        points.push((x, y));
                    }
                }
            }
            points.sort_unstable();
            points
        };
        let expected = |reach: PixelRect, clip: PixelRect| -> Vec<(i32, i32)> {
            let mut points = Vec::new();
            for y in reach.top..reach.bottom {
                for x in reach.left..reach.right {
                    let inside =
                        x >= clip.left && x < clip.right && y >= clip.top && y < clip.bottom;
                    if !inside {
                        points.push((x, y));
                    }
                }
            }
            points.sort_unstable();
            points
        };
        let reach = px(10, 10, 30, 20);
        // Inside, each edge crossed, corners, fully outside, and empty.
        for clip in [
            px(0, 0, 100, 100),
            px(15, 0, 100, 100),
            px(0, 0, 25, 100),
            px(0, 12, 100, 100),
            px(0, 0, 100, 15),
            px(15, 12, 25, 15),
            px(25, 15, 100, 100),
            px(40, 40, 50, 50),
            px(0, 0, 0, 0),
        ] {
            assert_eq!(covered(reach, clip), expected(reach, clip), "{clip:?}");
        }
        assert!(covered(reach, px(0, 0, 100, 100)).is_empty());
        assert!(covered(px(5, 5, 5, 9), px(0, 0, 100, 100)).is_empty());
    }

    #[test]
    fn text_never_changes_pixels_outside_the_clip() {
        const SENTINEL: u32 = 0x0012_3456;
        for dpi in [Dpi::new(96), Dpi::new(144)] {
            let mut g = Graphics::new(HWND::default(), (240, 80), dpi).unwrap();
            let text = "A label long enough to need trimming";
            let rect = Rect::new(10.0, 2.0, 150.0, 45.0);
            let clip = g.to_pixels(Rect::new(40.0, 10.0, 100.0, 35.0));
            g.dib.surface().fill(SENTINEL);
            g.text
                .draw(
                    &mut g.dib,
                    dpi,
                    text,
                    (rect, clip),
                    TextStyle::Body,
                    Color::rgb(0xff_ff_ff),
                )
                .unwrap();
            let mut inside = 0;
            let mut surface = g.dib.surface();
            for y in 0..surface.height {
                for (x, value) in surface.row(y).iter().copied().enumerate() {
                    if (clip.left..clip.right).contains(&(x as i32))
                        && (clip.top..clip.bottom).contains(&y)
                    {
                        inside += usize::from(value != SENTINEL);
                    } else {
                        assert_eq!(value, SENTINEL, "pixel ({x}, {y}) changed");
                    }
                }
            }
            assert!(inside > 0);
        }
    }
}
