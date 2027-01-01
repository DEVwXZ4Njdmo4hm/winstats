//! Premultiplied BGRA framebuffer with simple primitives, GDI-rendered text,
//! and presentation through UpdateLayeredWindow (per-pixel alpha).

use crate::util::{pcwstr, wide};
use std::collections::HashMap;
use std::rc::Rc;
use windows::Win32::Foundation::{COLORREF, HWND, POINT, RECT, SIZE};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::WindowsAndMessaging::{ULW_ALPHA, UpdateLayeredWindow, UpdateLayeredWindowIndirect, UPDATELAYEREDWINDOWINFO};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Color {
    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b, a: 255 }
    }
    pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }
    pub fn alpha(self, a: f32) -> Self {
        Self { a: (self.a as f32 * a.clamp(0.0, 1.0)).round() as u8, ..self }
    }
    pub fn from_hex(s: &str) -> Option<Self> {
        let s = s.trim().trim_start_matches('#');
        if s.len() != 6 && s.len() != 8 {
            return None;
        }
        let v = u32::from_str_radix(s, 16).ok()?;
        if s.len() == 6 {
            Some(Self::rgb((v >> 16) as u8, (v >> 8) as u8, v as u8))
        } else {
            Some(Self::rgba((v >> 24) as u8, (v >> 16) as u8, (v >> 8) as u8, v as u8))
        }
    }
}

pub const WHITE: Color = Color::rgb(255, 255, 255);
pub const BLACK: Color = Color::rgb(0, 0, 0);
pub const GREEN: Color = Color::rgb(0x4C, 0xAF, 0x50);
pub const YELLOW: Color = Color::rgb(0xFF, 0xC1, 0x07);
pub const ORANGE: Color = Color::rgb(0xFF, 0x98, 0x00);
pub const RED: Color = Color::rgb(0xF4, 0x43, 0x36);

/// `c` moved towards white by `f` (0..1).
pub fn lighten_color(c: Color, f: f32) -> Color {
    let l = |v: u8| (v as f32 + (255.0 - v as f32) * f.clamp(0.0, 1.0)).round() as u8;
    Color::rgba(l(c.r), l(c.g), l(c.b), c.a)
}

/// `a` moved towards `b` by `f` (0..1), alpha included.
pub fn mix_color(a: Color, b: Color, f: f32) -> Color {
    let m = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * f).round() as u8;
    Color::rgba(m(a.r, b.r), m(a.g, b.g), m(a.b, b.b), m(a.a, b.a))
}

/// Colour for a 0..1 utilisation value: base below 0.6, then yellow, orange, red.
pub fn usage_color(v: f32, base: Color) -> Color {
    if v < 0.6 {
        base
    } else if v < 0.75 {
        YELLOW
    } else if v < 0.9 {
        ORANGE
    } else {
        RED
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct FontSpec {
    pub px: i32,
    pub weight: i32,
}

pub const FW_NORMAL: i32 = 400;
pub const FW_SEMIBOLD: i32 = 600;
const FW_BOLD: i32 = 700;

pub struct Canvas {
    pub w: i32,
    pub h: i32,
    /// premultiplied BGRA
    px: Vec<u32>,
    text: TextRenderer,
    dib: Option<Dib>,
}

impl Canvas {
    pub fn new() -> Self {
        Self { w: 0, h: 0, px: Vec::new(), text: TextRenderer::new(), dib: None }
    }

    pub fn resize(&mut self, w: i32, h: i32) {
        let w = w.max(1);
        let h = h.max(1);
        if w != self.w || h != self.h {
            self.w = w;
            self.h = h;
            self.px = vec![0; (w * h) as usize];
            self.dib = None;
        }
    }

    pub fn clear(&mut self) {
        self.px.iter_mut().for_each(|p| *p = 0);
    }

    #[inline]
    fn blend_px(&mut self, x: i32, y: i32, c: Color, coverage: f32) {
        if x < 0 || y < 0 || x >= self.w || y >= self.h {
            return;
        }
        let a = (c.a as f32 / 255.0) * coverage;
        if a <= 0.0 {
            return;
        }
        let idx = (y * self.w + x) as usize;
        let d = self.px[idx];
        let db = (d & 0xFF) as f32;
        let dg = ((d >> 8) & 0xFF) as f32;
        let dr = ((d >> 16) & 0xFF) as f32;
        let da = ((d >> 24) & 0xFF) as f32;
        let inv = 1.0 - a;
        let nb = c.b as f32 * a + db * inv;
        let ng = c.g as f32 * a + dg * inv;
        let nr = c.r as f32 * a + dr * inv;
        let na = 255.0 * a + da * inv;
        self.px[idx] = (na.round() as u32) << 24
            | (nr.round() as u32) << 16
            | (ng.round() as u32) << 8
            | (nb.round() as u32);
    }

    pub fn fill_rect(&mut self, x: i32, y: i32, w: i32, h: i32, c: Color) {
        let (x0, x1) = (x.max(0), x.saturating_add(w).min(self.w));
        if c.a == 0 || x1 <= x0 {
            return;
        }
        let rows = y.max(0)..y.saturating_add(h).min(self.h);
        if c.a == 255 {
            let pixel = u32::from_le_bytes([c.b, c.g, c.r, 255]);
            for yy in rows {
                let row = yy as usize * self.w as usize;
                self.px[row + x0 as usize..row + x1 as usize].fill(pixel);
            }
            return;
        }
        for yy in rows {
            for xx in x0..x1 {
                self.blend_px(xx, yy, c, 1.0);
            }
        }
    }

    /// Fill a bar growing up from `bottom` (exclusive) with fractional height:
    /// the top-most partial pixel row gets partial coverage.
    pub fn fill_bar(&mut self, x: i32, bottom: i32, w: i32, h: f32, c: Color) {
        if h <= 0.0 {
            return;
        }
        let full = h.floor() as i32;
        let frac = h - full as f32;
        self.fill_rect(x, bottom - full, w, full, c);
        if frac > 0.02 {
            let yy = bottom - full - 1;
            for xx in x.max(0)..(x + w).min(self.w) {
                self.blend_px(xx, yy, c, frac);
            }
        }
    }

    /// 1px outline with softened corners.
    pub fn stroke_round_rect(&mut self, x: i32, y: i32, w: i32, h: i32, c: Color) {
        if w < 3 || h < 3 {
            return;
        }
        let x2 = x + w - 1;
        let y2 = y + h - 1;
        for xx in (x + 1)..x2 {
            self.blend_px(xx, y, c, 1.0);
            self.blend_px(xx, y2, c, 1.0);
        }
        for yy in (y + 1)..y2 {
            self.blend_px(x, yy, c, 1.0);
            self.blend_px(x2, yy, c, 1.0);
        }
        for (cx, cy) in [(x, y), (x2, y), (x, y2), (x2, y2)] {
            self.blend_px(cx, cy, c, 0.35);
        }
    }

    pub fn fill_circle(&mut self, cx: f32, cy: f32, r: f32, c: Color) {
        let x0 = (cx - r - 1.0).floor() as i32;
        let x1 = (cx + r + 1.0).ceil() as i32;
        let y0 = (cy - r - 1.0).floor() as i32;
        let y1 = (cy + r + 1.0).ceil() as i32;
        for y in y0..=y1 {
            for x in x0..=x1 {
                let dx = x as f32 + 0.5 - cx;
                let dy = y as f32 + 0.5 - cy;
                let d = (dx * dx + dy * dy).sqrt();
                let cov = (r - d + 0.5).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.blend_px(x, y, c, cov);
                }
            }
        }
    }

    /// Filled line chart: `values` in 0..1, right-aligned in the box. With fewer samples than
    /// columns the series is stretched across the full width (linear interpolation); with more,
    /// the last `w` samples are drawn one per column.
    pub fn line_chart(&mut self, x: i32, y: i32, w: i32, h: i32, values: &[f32], line: Color, fill: Color) {
        if w <= 0 || h <= 0 || values.is_empty() {
            return;
        }
        let stretched: Vec<f32>;
        let series: &[f32] = if values.len() >= 2 && (values.len() as i32) < w {
            let n = values.len();
            stretched = (0..w)
                .map(|i| {
                    let pos = i as f32 * (n - 1) as f32 / (w - 1).max(1) as f32;
                    let a = pos.floor() as usize;
                    let b = (a + 1).min(n - 1);
                    let t = pos - a as f32;
                    values[a] * (1.0 - t) + values[b] * t
                })
                .collect();
            &stretched
        } else {
            values
        };
        let n = series.len().min(w as usize);
        let start = series.len() - n;
        let x0 = x + w - n as i32;
        let mut prev_top: Option<i32> = None;
        for (i, v) in series[start..].iter().enumerate() {
            let col = x0 + i as i32;
            let vh = v.clamp(0.0, 1.0) * h as f32;
            self.fill_bar(col, y + h, 1, vh, fill);
            let top = (y + h - vh.round() as i32).clamp(y, y + h - 1);
            self.blend_px(col, top, line, 1.0);
            if let Some(pt) = prev_top {
                let (a, b) = if pt < top { (pt, top) } else { (top, pt) };
                for yy in a..b {
                    self.blend_px(col, yy, line, 0.6);
                }
            }
            prev_top = Some(top);
        }
    }

    /// Popup area chart: `values` in 0..1, right-aligned and stretched like `line_chart`, with an
    /// antialiased line of `width` px over a gradient shared by all columns of the series.
    pub fn area_chart(&mut self, x: i32, y: i32, w: i32, h: i32, values: &[f32], line: Color, fill_alpha: f32, width: f32) {
        if w <= 1 || h <= 1 || values.is_empty() {
            return;
        }
        let n = values.len();
        // one value per column: stretched when short, the newest `w` when long
        let cols: Vec<f32> = if n >= 2 && (n as i32) < w {
            (0..w)
                .map(|i| {
                    let pos = i as f32 * (n - 1) as f32 / (w - 1) as f32;
                    let a = pos.floor() as usize;
                    let b = (a + 1).min(n - 1);
                    let t = pos - a as f32;
                    values[a] * (1.0 - t) + values[b] * t
                })
                .collect()
        } else {
            values[n.saturating_sub(w as usize)..].to_vec()
        };
        let x0 = x + w - cols.len() as i32;
        let bottom = (y + h) as f32;
        let top_of = |v: f32| bottom - v.clamp(0.0, 1.0) * (h as f32 - width);
        if fill_alpha > 0.0 {
            // A gradient starting at each column's height makes slopes look striped.
            let peak = top_of(cols.iter().copied().fold(0.0, f32::max));
            let span = (bottom - peak).max(1.0);
            for (i, v) in cols.iter().enumerate() {
                let cx = x0 + i as i32;
                let ty = top_of(*v);
                for yy in (ty.floor() as i32).max(y)..(y + h) {
                    let cov = ((yy as f32 + 1.0).min(bottom) - (yy as f32).max(ty)).clamp(0.0, 1.0);
                    let k = 1.0 - ((yy as f32 - peak) / span).clamp(0.0, 1.0);
                    let a = fill_alpha * (0.12 + 0.88 * k);
                    if cov > 0.0 {
                        self.blend_px(cx, yy, line, cov * a);
                    }
                }
            }
        }
        for i in 1..cols.len() {
            let (ax, bx) = ((x0 + i as i32 - 1) as f32 + 0.5, (x0 + i as i32) as f32 + 0.5);
            self.draw_line(ax, top_of(cols[i - 1]), bx, top_of(cols[i]), width, line);
        }
    }

    /// Composite the card behind its contents once layout has established its height.
    pub fn under_round_rect(&mut self, x: i32, y: i32, w: i32, h: i32, r: f32, fill: Color, stroke: Option<Color>) {
        let r = r.min(w as f32 / 2.0).min(h as f32 / 2.0).max(0.0);
        let edge = (r.ceil() as i32).max(1);
        let background = Self::under_pixel(0, fill, 1.0);
        for yy in y.max(0)..(y + h).min(self.h) {
            let middle = yy >= y + edge && yy < y + h - edge;
            for xx in x.max(0)..(x + w).min(self.w) {
                let px = &mut self.px[(yy * self.w + xx) as usize];
                // Most of a card is blank. Only the rim and corners need coverage tests.
                if xx > x && xx < x + w - 1 && yy > y && yy < y + h - 1
                    && (middle || (xx >= x + edge && xx < x + w - edge))
                {
                    *px = if *px == 0 { background } else { Self::under_pixel(*px, fill, 1.0) };
                    continue;
                }
                let outer = round_rect_coverage(xx, yy, x, y, w, h, r);
                if outer <= 0.0 {
                    continue;
                }
                if let Some(s) = stroke {
                    let inner = round_rect_coverage(xx, yy, x + 1, y + 1, w - 2, h - 2, (r - 1.0).max(0.0));
                    *px = Self::under_pixel(*px, s, (outer - inner).clamp(0.0, 1.0));
                }
                *px = Self::under_pixel(*px, fill, outer);
            }
        }
    }

    #[inline]
    fn under_pixel(d: u32, c: Color, coverage: f32) -> u32 {
        let room = 255 - (d >> 24);
        if room == 0 || coverage <= 0.0 {
            return d;
        }
        let a = c.a as f32 / 255.0 * coverage * room as f32 / 255.0;
        let ch = |shift: u32, v: f32| (((d >> shift) & 0xFF) as f32 + v * a).round().min(255.0) as u32;
        ch(24, 255.0) << 24 | ch(16, c.r as f32) << 16 | ch(8, c.g as f32) << 8 | ch(0, c.b as f32)
    }

    /// Pie slice: angles in radians, 0 at 12 o'clock, clockwise; `start <= end`, end - start <= 2π.
    pub fn fill_pie(&mut self, cx: f32, cy: f32, r: f32, start: f32, end: f32, c: Color) {
        let x0 = (cx - r - 1.0).floor() as i32;
        let x1 = (cx + r + 1.0).ceil() as i32;
        let y0 = (cy - r - 1.0).floor() as i32;
        let y1 = (cy + r + 1.0).ceil() as i32;
        let tau = std::f32::consts::PI * 2.0;
        for y in y0..=y1 {
            for x in x0..=x1 {
                // 2x2 supersampling keeps the radial edges smooth
                let mut cov = 0.0;
                for (sx, sy) in [(0.25, 0.25), (0.75, 0.25), (0.25, 0.75), (0.75, 0.75)] {
                    let dx = x as f32 + sx - cx;
                    let dy = y as f32 + sy - cy;
                    let d = (dx * dx + dy * dy).sqrt();
                    if d > r {
                        continue;
                    }
                    let mut a = dx.atan2(-dy);
                    if a < 0.0 {
                        a += tau;
                    }
                    if a >= start && a < end {
                        cov += 0.25;
                    }
                }
                if cov > 0.0 {
                    self.blend_px(x, y, c, cov);
                }
            }
        }
    }

    /// Antialiased filled rounded rectangle.
    pub fn fill_round_rect(&mut self, x: i32, y: i32, w: i32, h: i32, r: f32, c: Color) {
        let r = r.min(w as f32 / 2.0).min(h as f32 / 2.0).max(0.0);
        for yy in y.max(0)..(y + h).min(self.h) {
            for xx in x.max(0)..(x + w).min(self.w) {
                let cov = round_rect_coverage(xx, yy, x, y, w, h, r);
                if cov > 0.0 {
                    self.blend_px(xx, yy, c, cov);
                }
            }
        }
    }

    /// Columns `from..to` of a rounded rectangle: the parts of a bar in several colours, each
    /// pixel painted once (overlapping translucent pieces would show darker seams).
    pub fn fill_round_rect_cols(&mut self, x: i32, y: i32, w: i32, h: i32, r: f32, from: i32, to: i32, c: Color) {
        let r = r.min(w as f32 / 2.0).min(h as f32 / 2.0).max(0.0);
        for yy in y.max(0)..(y + h).min(self.h) {
            for xx in from.max(x).max(0)..to.min(x + w).min(self.w) {
                let cov = round_rect_coverage(xx, yy, x, y, w, h, r);
                if cov > 0.0 {
                    self.blend_px(xx, yy, c, cov);
                }
            }
        }
    }

    /// Soft drop shadow of a rounded rectangle fading out over `blur` px; only painted outside
    /// the rectangle itself, so a translucent card drawn on top is not darkened.
    pub fn fill_shadow(&mut self, x: i32, y: i32, w: i32, h: i32, r: f32, blur: f32, dy: i32, c: Color) {
        let r = r.min(w as f32 / 2.0).min(h as f32 / 2.0).max(0.0);
        let (cx, cy) = (x as f32 + w as f32 / 2.0, (y + dy) as f32 + h as f32 / 2.0);
        let (hx, hy) = (w as f32 / 2.0 - r, h as f32 / 2.0 - r);
        let b = blur.ceil() as i32;
        for yy in (y + dy - b).max(0)..(y + dy + h + b).min(self.h) {
            for xx in (x - b).max(0)..(x + w + b).min(self.w) {
                let qx = (xx as f32 + 0.5 - cx).abs() - hx;
                let qy = (yy as f32 + 0.5 - cy).abs() - hy;
                let d = (qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r).max(0.0);
                let f = (1.0 - d / blur).clamp(0.0, 1.0);
                let cov = f * f * (1.0 - round_rect_coverage(xx, yy, x, y, w, h, r));
                if cov > 0.0 {
                    self.blend_px(xx, yy, c, cov);
                }
            }
        }
    }

    /// Antialiased 1px rounded outline.
    pub fn stroke_round_rect_r(&mut self, x: i32, y: i32, w: i32, h: i32, r: f32, c: Color) {
        let r = r.min(w as f32 / 2.0).min(h as f32 / 2.0).max(0.0);
        for yy in y.max(0)..(y + h).min(self.h) {
            for xx in x.max(0)..(x + w).min(self.w) {
                let outer = round_rect_coverage(xx, yy, x, y, w, h, r);
                let inner = round_rect_coverage(xx, yy, x + 1, y + 1, w - 2, h - 2, (r - 1.0).max(0.0));
                let cov = (outer - inner).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.blend_px(xx, yy, c, cov);
                }
            }
        }
    }

    /// Draw premultiplied BGRA pixels (`sw` x `sh`) scaled to `w` x `h` at (x, y): bilinear when
    /// shrinking or growing a little, which is what 32 px icons drawn at 24 px need.
    pub fn draw_image(&mut self, src: &[u32], sw: i32, sh: i32, x: i32, y: i32, w: i32, h: i32) {
        if sw <= 0 || sh <= 0 || w <= 0 || h <= 0 || src.len() < (sw * sh) as usize {
            return;
        }
        for dy in 0..h {
            let ty = y + dy;
            if ty < 0 || ty >= self.h {
                continue;
            }
            let fy = ((dy as f32 + 0.5) * sh as f32 / h as f32 - 0.5).clamp(0.0, (sh - 1) as f32);
            let y0 = fy.floor() as i32;
            let y1 = (y0 + 1).min(sh - 1);
            let wy = fy - y0 as f32;
            for dx in 0..w {
                let tx = x + dx;
                if tx < 0 || tx >= self.w {
                    continue;
                }
                let fx = ((dx as f32 + 0.5) * sw as f32 / w as f32 - 0.5).clamp(0.0, (sw - 1) as f32);
                let x0 = fx.floor() as i32;
                let x1 = (x0 + 1).min(sw - 1);
                let wx = fx - x0 as f32;
                let sample = |shift: u32| -> f32 {
                    let p = |xx: i32, yy: i32| ((src[(yy * sw + xx) as usize] >> shift) & 0xFF) as f32;
                    let top = p(x0, y0) * (1.0 - wx) + p(x1, y0) * wx;
                    let bot = p(x0, y1) * (1.0 - wx) + p(x1, y1) * wx;
                    top * (1.0 - wy) + bot * wy
                };
                let sa = sample(24);
                if sa <= 0.5 {
                    continue;
                }
                let (sr, sg, sb) = (sample(16), sample(8), sample(0));
                let idx = (ty * self.w + tx) as usize;
                let d = self.px[idx];
                let inv = 1.0 - sa / 255.0;
                let ch = |s: f32, shift: u32| (s + ((d >> shift) & 0xFF) as f32 * inv).round().min(255.0) as u32;
                self.px[idx] = ch(sa, 24) << 24 | ch(sr, 16) << 16 | ch(sg, 8) << 8 | ch(sb, 0);
            }
        }
    }

    /// Antialiased straight line of `width` px between two points.
    pub fn draw_line(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, width: f32, c: Color) {
        let hw = width / 2.0;
        let (dx, dy) = (x1 - x0, y1 - y0);
        let len2 = dx * dx + dy * dy;
        let minx = (x0.min(x1) - hw - 1.0).floor() as i32;
        let maxx = (x0.max(x1) + hw + 1.0).ceil() as i32;
        let miny = (y0.min(y1) - hw - 1.0).floor() as i32;
        let maxy = (y0.max(y1) + hw + 1.0).ceil() as i32;
        for y in miny..=maxy {
            for x in minx..=maxx {
                let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                let t = if len2 > 0.0 { (((px - x0) * dx + (py - y0) * dy) / len2).clamp(0.0, 1.0) } else { 0.0 };
                let (cx, cy) = (x0 + dx * t, y0 + dy * t);
                let d = ((px - cx) * (px - cx) + (py - cy) * (py - cy)).sqrt();
                let cov = (hw + 0.5 - d).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.blend_px(x, y, c, cov);
                }
            }
        }
    }

    /// Sankey-style band from a vertical span at `x0` (`y0a`..`y0b`) to one at `x1`
    /// (`y1a`..`y1b`), eased along a smoothstep curve; edges antialiased. With `pulse` =
    /// Some((phase, period, strength)) bright bands travel left to right along it.
    pub fn fill_ribbon(&mut self, x0: f32, x1: f32, (y0a, y0b): (f32, f32), (y1a, y1b): (f32, f32), c: Color, pulse: Option<(f32, f32, f32)>) {
        if x1 <= x0 {
            return;
        }
        let glow = Color { a: 255, ..lighten_color(c, 0.45) };
        for x in (x0.floor() as i32).max(0)..(x1.ceil() as i32).min(self.w) {
            let px = x as f32 + 0.5;
            let t = ((px - x0) / (x1 - x0)).clamp(0.0, 1.0);
            let s = t * t * (3.0 - 2.0 * t);
            let top = y0a + (y1a - y0a) * s;
            let bot = y0b + (y1b - y0b) * s;
            // partial columns at the ends
            let xcov = ((px + 0.5).min(x1) - (px - 0.5).max(x0)).clamp(0.0, 1.0);
            let bright = match pulse {
                Some((phase, period, strength)) if period > 0.0 => {
                    let p = ((px - x0) / period - phase).rem_euclid(1.0);
                    // soft bump centred in the period
                    let d = (p - 0.5) / 0.18;
                    strength * (-d * d).exp()
                }
                _ => 0.0,
            };
            // the column's colour with its share of the pulse mixed in: one blend per pixel
            let col = if bright > 0.01 { mix_color(c, glow, bright.min(1.0)) } else { c };
            // integer blend for the fully covered pixels (most of a band): alpha in 0..=256
            let a8 = col.a as u32 + (col.a as u32 >> 7);
            let inv = 256 - a8;
            let (tr, tg, tb, ta) = (col.r as u32 * a8, col.g as u32 * a8, col.b as u32 * a8, 255 * a8);
            let full_x = xcov >= 0.999;
            for y in (top.floor() as i32).max(0)..(bot.ceil() as i32).min(self.h) {
                let py = y as f32;
                let cov = ((py + 1.0).min(bot) - py.max(top)).clamp(0.0, 1.0) * xcov;
                if cov >= 0.999 && full_x {
                    let i = (y * self.w + x) as usize;
                    let d = self.px[i];
                    let ch = |shift: u32, t: u32| ((t + ((d >> shift) & 0xFF) * inv) >> 8).min(255);
                    self.px[i] = ch(24, ta) << 24 | ch(16, tr) << 16 | ch(8, tg) << 8 | ch(0, tb);
                } else if cov > 0.0 {
                    self.blend_px(x, y, col, cov);
                }
            }
        }
    }

    /// Dashed antialiased curve along the same easing as `fill_ribbon`: a flow whose size is not
    /// known.
    pub fn dashed_curve(&mut self, x0: f32, x1: f32, y0: f32, y1: f32, width: f32, dash: f32, c: Color) {
        let n = ((x1 - x0) / 2.0).ceil().max(1.0) as i32;
        let at = |i: i32| {
            let t = i as f32 / n as f32;
            let s = t * t * (3.0 - 2.0 * t);
            (x0 + (x1 - x0) * t, y0 + (y1 - y0) * s)
        };
        let mut run = 0.0;
        for i in 0..n {
            let ((ax, ay), (bx, by)) = (at(i), at(i + 1));
            let len = (bx - ax).hypot(by - ay);
            if (run / dash) as i32 % 2 == 0 {
                self.draw_line(ax, ay, bx, by, width, c);
            }
            run += len;
        }
    }

    /// Write the canvas over an opaque background as a 32-bit BMP (preview tests).
    #[cfg(test)]
    pub fn save_bmp(&self, path: &std::path::Path, bg: Color) -> std::io::Result<()> {
        let (w, h) = (self.w as u32, self.h as u32);
        let mut out = Vec::with_capacity(54 + (w * h * 4) as usize);
        out.extend_from_slice(b"BM");
        out.extend_from_slice(&(54 + w * h * 4).to_le_bytes());
        out.extend_from_slice(&[0; 4]);
        out.extend_from_slice(&54u32.to_le_bytes());
        out.extend_from_slice(&40u32.to_le_bytes());
        out.extend_from_slice(&(w as i32).to_le_bytes());
        out.extend_from_slice(&(-(h as i32)).to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&32u16.to_le_bytes());
        out.extend_from_slice(&[0; 24]);
        for p in &self.px {
            let a = ((p >> 24) & 0xFF) as f32 / 255.0;
            let ch = |s: u32, b: u8| (((p >> s) & 0xFF) as f32 + b as f32 * (1.0 - a)).round().min(255.0) as u8;
            out.extend_from_slice(&[ch(0, bg.b), ch(8, bg.g), ch(16, bg.r), 255]);
        }
        std::fs::write(path, out)
    }

    /// Copy of the pixels in a rectangle (clipped to the canvas), for putting them back later.
    pub fn copy_region(&self, x: i32, y: i32, w: i32, h: i32) -> Vec<u32> {
        let mut out = vec![0u32; (w.max(0) * h.max(0)) as usize];
        for yy in 0..h {
            for xx in 0..w {
                let (sx, sy) = (x + xx, y + yy);
                if sx >= 0 && sy >= 0 && sx < self.w && sy < self.h {
                    out[(yy * w + xx) as usize] = self.px[(sy * self.w + sx) as usize];
                }
            }
        }
        out
    }

    /// Put pixels saved by `copy_region` back.
    pub fn put_region(&mut self, x: i32, y: i32, w: i32, h: i32, px: &[u32]) {
        if px.len() < (w.max(0) * h.max(0)) as usize {
            return;
        }
        // whole rows at once, clipped to the canvas
        let x0 = x.max(0);
        let x1 = (x + w).min(self.w);
        if x1 <= x0 {
            return;
        }
        for yy in 0..h {
            let dy = y + yy;
            if dy < 0 || dy >= self.h {
                continue;
            }
            let src = (yy * w + (x0 - x)) as usize;
            let dst = (dy * self.w + x0) as usize;
            let n = (x1 - x0) as usize;
            self.px[dst..dst + n].copy_from_slice(&px[src..src + n]);
        }
    }

    /// Composite a rectangle of another canvas onto this one at (dx, dy).
    pub fn blit_rect(&mut self, src: &Canvas, sx: i32, sy: i32, w: i32, h: i32, dx: i32, dy: i32) {
        // Clip to both canvases before converting negative offsets to slice indices.
        let x0 = 0.max(sx.saturating_neg()).max(dx.saturating_neg());
        let x1 = w.min(src.w.saturating_sub(sx)).min(self.w.saturating_sub(dx));
        let y0 = 0.max(sy.saturating_neg()).max(dy.saturating_neg());
        let y1 = h.min(src.h.saturating_sub(sy)).min(self.h.saturating_sub(dy));
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        let len = (x1 - x0) as usize;
        for yy in y0..y1 {
            let from = (sy + yy) as usize * src.w as usize + (sx + x0) as usize;
            let to = (dy + yy) as usize * self.w as usize + (dx + x0) as usize;
            let row = &mut self.px[to..to + len];
            for (&s, pixel) in src.px[from..from + len].iter().zip(row) {
                let sa = s >> 24;
                if sa == 0 {
                    continue;
                }
                if sa == 255 {
                    *pixel = s;
                    continue;
                }
                let d = *pixel;
                let inv = 255 - sa;
                let ch = |shift: u32| ((s >> shift) & 0xFF) + ((d >> shift) & 0xFF) * inv / 255;
                *pixel = ch(24).min(255) << 24 | ch(16).min(255) << 16 | ch(8).min(255) << 8 | ch(0).min(255);
            }
        }
    }

    /// Height of the last non-transparent row + 1 (0 when empty).
    pub fn used_height(&self) -> i32 {
        for y in (0..self.h).rev() {
            let row = &self.px[(y * self.w) as usize..((y + 1) * self.w) as usize];
            if row.iter().any(|p| p >> 24 != 0) {
                return y + 1;
            }
        }
        0
    }

    /// Draw text truncated with an ellipsis to fit `max_w`.
    pub fn draw_text_clipped(&mut self, text: &str, x: i32, y: i32, max_w: i32, font: FontSpec, c: Color) -> (i32, i32) {
        if self.measure_text(text, font).0 <= max_w {
            return self.draw_text(text, x, y, font, c);
        }
        let chars: Vec<char> = text.chars().collect();
        let mut n = chars.len();
        while n > 1 {
            n -= 1;
            let s: String = chars[..n].iter().collect::<String>().trim_end().to_string() + "…";
            if self.measure_text(&s, font).0 <= max_w {
                return self.draw_text(&s, x, y, font, c);
            }
        }
        (0, 0)
    }

    pub fn measure_text(&mut self, text: &str, font: FontSpec) -> (i32, i32) {
        let layout = self.text.layout(text, font);
        (layout.w, layout.h)
    }

    /// Top and height of the visible ink, excluding the font's line padding.
    pub fn ink_bounds_y(&mut self, text: &str, font: FontSpec) -> (i32, i32) {
        let Some(g) = self.text.render(text, font) else { return (0, 0) };
        let visible = |row: &[u8]| row.iter().any(|&v| v != 0);
        let rows = g.cov.chunks_exact(g.w as usize);
        let Some(top) = rows.clone().position(visible) else { return (0, 0) };
        let bottom = rows.rev().position(visible).unwrap_or(0);
        (top as i32, g.h - (top + bottom) as i32)
    }

    /// Draw text with its top-left corner at (x, y). Returns the rendered size.
    pub fn draw_text(&mut self, text: &str, x: i32, y: i32, font: FontSpec, c: Color) -> (i32, i32) {
        let Some(g) = self.text.render(text, font) else { return (0, 0) };
        for gy in 0..g.h {
            for gx in 0..g.w {
                let cov = g.cov[(gy * g.w + gx) as usize] as f32 / 255.0;
                if cov > 0.0 {
                    self.blend_px(x + gx, y + gy, c, cov);
                }
            }
        }
        (g.w, g.h)
    }

    /// Push the framebuffer to a layered window (keeps the window position).
    pub fn present(&mut self, hwnd: HWND) -> windows::core::Result<()> {
        self.present_impl(hwnd, None)
    }

    /// Push the framebuffer to a top-level layered window and move it to screen (x, y).
    pub fn present_at(&mut self, hwnd: HWND, x: i32, y: i32) -> windows::core::Result<()> {
        self.present_impl(hwnd, Some(POINT { x, y }))
    }

    /// Present only the rect (rx, ry, rw, rh) of the framebuffer (an animation frame): just that
    /// part is copied and handed to the compositor. Falls back to a full present before the
    /// first one or after a resize.
    pub fn present_region(&mut self, hwnd: HWND, x: i32, y: i32, rx: i32, ry: i32, rw: i32, rh: i32) -> windows::core::Result<()> {
        let Some((rx, ry, rw, rh)) = self.clip_region(rx, ry, rw, rh) else { return Ok(()) };
        if self.dib.as_ref().map(|d| d.w != self.w || d.h != self.h).unwrap_or(true) {
            return self.present_at(hwnd, x, y);
        }
        let dib = self.dib.as_mut().unwrap();
        dib.copy_region(&self.px, rx, ry, rw, rh);
        let size = SIZE { cx: self.w, cy: self.h };
        let src = POINT { x: 0, y: 0 };
        let dst = POINT { x, y };
        let blend = BLENDFUNCTION { BlendOp: 0, BlendFlags: 0, SourceConstantAlpha: 255, AlphaFormat: 1 };
        let dirty = RECT { left: rx, top: ry, right: rx + rw, bottom: ry + rh };
        let info = UPDATELAYEREDWINDOWINFO {
            cbSize: std::mem::size_of::<UPDATELAYEREDWINDOWINFO>() as u32,
            hdcDst: HDC::default(),
            pptDst: &dst,
            psize: &size,
            hdcSrc: dib.hdc,
            pptSrc: &src,
            crKey: COLORREF(0),
            pblend: &blend,
            dwFlags: ULW_ALPHA,
            prcDirty: &dirty,
        };
        unsafe { UpdateLayeredWindowIndirect(hwnd, &info).ok() }
    }

    /// Paint only a rect of the framebuffer onto a window DC (non-layered windows).
    pub fn paint_dc_region(&mut self, hdc: HDC, rx: i32, ry: i32, rw: i32, rh: i32) {
        let Some((rx, ry, rw, rh)) = self.clip_region(rx, ry, rw, rh) else { return };
        if self.dib.as_ref().map(|d| d.w != self.w || d.h != self.h).unwrap_or(true) {
            self.paint_dc(hdc);
            return;
        }
        let dib = self.dib.as_mut().unwrap();
        dib.copy_region(&self.px, rx, ry, rw, rh);
        unsafe {
            let _ = BitBlt(hdc, rx, ry, rw, rh, Some(dib.hdc), rx, ry, SRCCOPY);
        }
    }

    fn clip_region(&self, rx: i32, ry: i32, rw: i32, rh: i32) -> Option<(i32, i32, i32, i32)> {
        let x0 = rx.max(0);
        let y0 = ry.max(0);
        let x1 = (rx + rw).min(self.w);
        let y1 = (ry + rh).min(self.h);
        (x1 > x0 && y1 > y0).then(|| (x0, y0, x1 - x0, y1 - y0))
    }

    /// Copy the framebuffer, alpha included, onto a window DC (a non-layered window whose
    /// client area DWM composites with that alpha over a backdrop).
    pub fn paint_dc(&mut self, hdc: HDC) {
        self.paint_dc_at(hdc, 0, 0);
    }

    /// Paint a single item at its offset in a shared menu DC.
    pub fn paint_dc_at(&mut self, hdc: HDC, x: i32, y: i32) {
        if self.dib.as_ref().map(|d| d.w != self.w || d.h != self.h).unwrap_or(true) {
            match Dib::new(self.w, self.h) {
                Ok(d) => self.dib = Some(d),
                Err(_) => return,
            }
        }
        let dib = self.dib.as_mut().unwrap();
        dib.copy_from(&self.px);
        unsafe {
            let _ = BitBlt(hdc, x, y, self.w, self.h, Some(dib.hdc), 0, 0, SRCCOPY);
        }
    }

    fn present_impl(&mut self, hwnd: HWND, dst: Option<POINT>) -> windows::core::Result<()> {
        if self.dib.as_ref().map(|d| d.w != self.w || d.h != self.h).unwrap_or(true) {
            self.dib = Some(Dib::new(self.w, self.h)?);
        }
        let dib = self.dib.as_mut().unwrap();
        dib.copy_from(&self.px);
        let size = SIZE { cx: self.w, cy: self.h };
        let src = POINT { x: 0, y: 0 };
        // AC_SRC_OVER = 0, AC_SRC_ALPHA = 1
        let blend = BLENDFUNCTION { BlendOp: 0, BlendFlags: 0, SourceConstantAlpha: 255, AlphaFormat: 1 };
        unsafe {
            UpdateLayeredWindow(
                hwnd,
                None,
                dst.as_ref().map(|p| p as *const POINT),
                Some(&size),
                Some(dib.hdc),
                Some(&src),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            )
        }
    }
}

#[test]
fn card_background_preserves_content_and_clips_at_the_canvas_edge() {
    let mut canvas = Canvas::new();
    canvas.resize(32, 24);
    let fill = Color::rgba(24, 48, 96, 192);
    for (x, y, w, h, r) in [(2, 2, 26, 18, 5.5), (-4, -7, 44, 27, 8.0), (3, 5, 1, 2, 0.0)] {
        canvas.clear();
        canvas.fill_rect(5, 5, 10, 4, WHITE);
        canvas.fill_rect(7, 11, 12, 3, WHITE.alpha(0.5));
        let mut expected = canvas.px.clone();
        for yy in 0..canvas.h {
            for xx in 0..canvas.w {
                let dst = &mut expected[(yy * canvas.w + xx) as usize];
                let outer = round_rect_coverage(xx, yy, x, y, w, h, r);
                let inner = round_rect_coverage(xx, yy, x + 1, y + 1, w - 2, h - 2, (r - 1.0).max(0.0));
                *dst = Canvas::under_pixel(*dst, BLACK, (outer - inner).clamp(0.0, 1.0));
                *dst = Canvas::under_pixel(*dst, fill, outer);
            }
        }
        canvas.under_round_rect(x, y, w, h, r, fill, Some(BLACK));
        assert_eq!(canvas.px, expected);
        assert_eq!(canvas.px[6 * 32 + 8], 0xffff_ffff);
    }
}

/// Pixel coverage (0..1) of a rounded rectangle, evaluated at the pixel centre with a 1px-wide AA ramp.
fn round_rect_coverage(px: i32, py: i32, x: i32, y: i32, w: i32, h: i32, r: f32) -> f32 {
    if w <= 0 || h <= 0 {
        return 0.0;
    }
    let cx = px as f32 + 0.5;
    let cy = py as f32 + 0.5;
    let left = x as f32;
    let top = y as f32;
    let right = (x + w) as f32;
    let bottom = (y + h) as f32;
    if cx < left || cx > right || cy < top || cy > bottom {
        return 0.0;
    }
    // distance to the nearest corner circle centre, only matters inside the corner squares
    let qx = if cx < left + r { left + r } else if cx > right - r { right - r } else { cx };
    let qy = if cy < top + r { top + r } else if cy > bottom - r { bottom - r } else { cy };
    let dx = cx - qx;
    let dy = cy - qy;
    if dx == 0.0 || dy == 0.0 {
        return 1.0;
    }
    let d = (dx * dx + dy * dy).sqrt();
    (r - d + 0.5).clamp(0.0, 1.0)
}

/// A 32bpp top-down DIB section selected into a memory DC.
struct Dib {
    w: i32,
    h: i32,
    hdc: HDC,
    hbm: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u32,
}

impl Dib {
    fn new(w: i32, h: i32) -> windows::core::Result<Self> {
        use windows::Win32::Foundation::{E_FAIL, E_INVALIDARG};
        if w <= 0 || h <= 0 || w.checked_mul(h).is_none() {
            return Err(E_INVALIDARG.into());
        }
        unsafe {
            let hdc = CreateCompatibleDC(None);
            if hdc.is_invalid() {
                return Err(E_FAIL.into());
            }
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
            // Until the bitmap is selected there is no Dib to release the DC on error.
            let hbm = match CreateDIBSection(Some(hdc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
                Ok(bitmap) => bitmap,
                Err(error) => {
                    let _ = DeleteDC(hdc);
                    return Err(error);
                }
            };
            if bits.is_null() {
                let _ = DeleteObject(hbm.into());
                let _ = DeleteDC(hdc);
                return Err(E_FAIL.into());
            }
            let old = SelectObject(hdc, hbm.into());
            if old.is_invalid() {
                let _ = DeleteObject(hbm.into());
                let _ = DeleteDC(hdc);
                return Err(E_FAIL.into());
            }
            Ok(Self { w, h, hdc, hbm, old, bits: bits as *mut u32 })
        }
    }
    fn copy_from(&mut self, px: &[u32]) {
        unsafe {
            std::ptr::copy_nonoverlapping(px.as_ptr(), self.bits, (self.w * self.h) as usize);
        }
    }

    /// Copy one rect (already inside the bitmap) of a same-sized framebuffer.
    fn copy_region(&mut self, px: &[u32], x: i32, y: i32, w: i32, h: i32) {
        for row in y..y + h {
            let at = (row * self.w + x) as usize;
            unsafe {
                std::ptr::copy_nonoverlapping(px.as_ptr().add(at), self.bits.add(at), w as usize);
            }
        }
    }
}

impl Drop for Dib {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.hdc, self.old);
            let _ = DeleteObject(self.hbm.into());
            let _ = DeleteDC(self.hdc);
        }
    }
}

const LATIN: &str = "RobotoMono Nerd Font";
const LATIN_SEMIBOLD: &str = "RobotoMono Nerd Font SmBd";
const CHINESE: &str = "HarmonyOS Sans SC";
const SYMBOLS: &str = "Segoe UI Symbol";

fn text_face(ch: char) -> &'static str {
    match ch {
        // The close and warning signs are missing from both preferred faces.
        '✕' | '⚠' => SYMBOLS,
        // Han characters, CJK punctuation, full-width forms and symbols missing from RobotoMono.
        '←' | '↑' | '→' | '↓' | '℃' | '℉' | '■' |
        '\u{2e80}'..='\u{303f}' | '\u{3100}'..='\u{31bf}' | '\u{3200}'..='\u{9fff}' |
        '\u{f900}'..='\u{faff}' | '\u{fe10}'..='\u{fe1f}' | '\u{fe30}'..='\u{fe4f}' |
        '\u{ff01}'..='\u{ff60}' | '\u{ffe0}'..='\u{ffe6}' | '\u{20000}'..='\u{323af}' => CHINESE,
        _ => LATIN,
    }
}

/// The physical face and weight used for both measuring and painting one run.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct FontKey {
    face: &'static str,
    px: i32,
    weight: i32,
}

impl FontKey {
    fn resolve(hdc: HDC, face: &'static str, spec: FontSpec) -> Self {
        let (face, weight) = match (face, spec.weight) {
            // GDI exposes the Nerd Font's SemiBold as a separate family. Requesting
            // 600 on the regular family can synthesize bold and change the advances.
            (LATIN, FW_SEMIBOLD) => {
                static EMPHASIS: std::sync::OnceLock<(&str, i32)> = std::sync::OnceLock::new();
                *EMPHASIS.get_or_init(|| {
                    if face_available(hdc, LATIN_SEMIBOLD, FW_SEMIBOLD) {
                        (LATIN_SEMIBOLD, FW_SEMIBOLD)
                    } else {
                        (LATIN, FW_BOLD)
                    }
                })
            }
            // HarmonyOS Sans SC has a native Bold but no SemiBold.
            (CHINESE, FW_SEMIBOLD) => (CHINESE, FW_BOLD),
            (SYMBOLS, _) => (face, FW_NORMAL),
            _ => (face, spec.weight),
        };
        Self { face, px: spec.px, weight }
    }

    fn create(self) -> HFONT {
        let name = wide(self.face);
        unsafe {
            CreateFontW(
                -self.px, 0, 0, 0, self.weight, 0, 0, 0, DEFAULT_CHARSET,
                OUT_TT_PRECIS, CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY,
                (DEFAULT_PITCH.0 | FF_DONTCARE.0) as u32,
                pcwstr(&name),
            )
        }
    }
}

/// Each canvas owns its GDI fonts.
#[derive(Default)]
struct Fonts(HashMap<FontKey, HFONT>);

impl Fonts {
    fn get(&mut self, key: FontKey) -> HFONT {
        *self.0.entry(key).or_insert_with(|| key.create())
    }
}

impl Drop for Fonts {
    fn drop(&mut self) {
        for (_, f) in self.0.drain() {
            unsafe { let _ = DeleteObject(f.into()); }
        }
    }
}

/// CreateFontW can silently substitute an unrelated family for a missing face.
fn face_available(hdc: HDC, face: &'static str, weight: i32) -> bool {
    let f = FontKey { face, px: 12, weight }.create();
    if f.is_invalid() {
        return false;
    }
    unsafe {
        let old = SelectObject(hdc, f.into());
        let mut got = [0u16; 64];
        let n = GetTextFaceW(hdc, Some(&mut got)) as usize;
        SelectObject(hdc, old);
        let _ = DeleteObject(f.into());
        let picked = String::from_utf16_lossy(&got[..n.min(got.len())]);
        picked.trim_end_matches('\0').eq_ignore_ascii_case(face)
    }
}

/// Look up borrowed strings without allocating on each frame. A label normally
/// has only one or two font sizes. Count each size towards the cache limit.
const TEXT_CACHE_MAX: usize = 4000;
#[derive(Default)]
struct TextCache {
    labels: HashMap<String, Vec<(FontSpec, Rc<TextLayout>)>>,
    count: usize,
}

impl TextCache {
    fn get(&self, text: &str, spec: FontSpec) -> Option<Rc<TextLayout>> {
        self.labels.get(text)?.iter().find(|(font, _)| *font == spec).map(|(_, layout)| Rc::clone(layout))
    }

    fn insert(&mut self, text: &str, spec: FontSpec, layout: Rc<TextLayout>) {
        if self.count >= TEXT_CACHE_MAX {
            self.labels.clear();
            self.count = 0;
        }
        self.labels.entry(text.to_owned()).or_default().push((spec, layout));
        self.count += 1;
    }
}

thread_local! {
    static TEXT_CACHE: std::cell::RefCell<TextCache> = std::cell::RefCell::default();
}

struct TextRun {
    font: FontKey,
    text: Vec<u16>,
    x: i32,
    ascent: i32,
}

#[derive(Default)]
struct TextLayout {
    runs: Vec<TextRun>,
    glyphs: std::cell::OnceCell<Option<Rc<Glyphs>>>,
    w: i32,
    h: i32,
    baseline: i32,
}

struct Glyphs {
    w: i32,
    h: i32,
    cov: Vec<u8>,
}

/// Renders text through GDI (grayscale antialiasing) into a coverage mask.
struct TextRenderer {
    hdc: HDC,
    fonts: Fonts,
}

impl TextRenderer {
    fn new() -> Self {
        Self { hdc: HDC::default(), fonts: Fonts::default() }
    }

    /// Only a new text layout needs a measurement DC. Drawing cached glyphs
    /// and compositing a canvas of existing pixels need none.
    fn measurement_dc(&mut self) -> Option<HDC> {
        if self.hdc.is_invalid() {
            self.hdc = unsafe { CreateCompatibleDC(None) };
        }
        (!self.hdc.is_invalid()).then_some(self.hdc)
    }

    /// Measurement and painting use the same runs, including their common baseline.
    /// Cache font keys, since each canvas owns its own font handles.
    fn layout(&mut self, text: &str, spec: FontSpec) -> Rc<TextLayout> {
        if let Some(layout) = TEXT_CACHE.with_borrow(|cache| cache.get(text, spec)) {
            return layout;
        }
        // Don't cache a failed allocation: the next frame can retry.
        let Some(layout) = self.layout_uncached(text, spec) else { return Rc::default() };
        let layout = Rc::new(layout);
        TEXT_CACHE.with_borrow_mut(|cache| cache.insert(text, spec, Rc::clone(&layout)));
        layout
    }

    fn layout_uncached(&mut self, mut text: &str, spec: FontSpec) -> Option<TextLayout> {
        let mut layout = TextLayout::default();
        if text.is_empty() { return Some(layout); }
        let hdc = self.measurement_dc()?;
        let mut descent = 0;
        while let Some(first) = text.chars().next() {
            let face = text_face(first);
            let end = text.find(|ch| text_face(ch) != face).unwrap_or(text.len());
            let run: Vec<u16> = text[..end].encode_utf16().collect();
            text = &text[end..];
            let font = FontKey::resolve(hdc, face, spec);
            let mut size = SIZE::default();
            let mut metrics = TEXTMETRICW::default();
            unsafe {
                let old = SelectObject(hdc, self.fonts.get(font).into());
                let _ = GetTextExtentPoint32W(hdc, &run, &mut size);
                let _ = GetTextMetricsW(hdc, &mut metrics);
                SelectObject(hdc, old);
            }
            layout.runs.push(TextRun { font, text: run, x: layout.w, ascent: metrics.tmAscent });
            layout.w += size.cx;
            layout.baseline = layout.baseline.max(metrics.tmAscent);
            descent = descent.max(metrics.tmDescent);
        }
        layout.h = layout.baseline + descent;
        Some(layout)
    }

    /// The coverage mask of a text, from the shared cache when it was drawn before: a popup
    /// redraws mostly the same labels every second, and GDI rendering is the slow part.
    fn render(&mut self, text: &str, spec: FontSpec) -> Option<Rc<Glyphs>> {
        let layout = self.layout(text, spec);
        layout.glyphs.get_or_init(|| self.render_uncached(&layout).map(Rc::new)).clone()
    }

    fn render_uncached(&mut self, layout: &TextLayout) -> Option<Glyphs> {
        let (w, h) = (layout.w, layout.h);
        if w <= 0 || h <= 0 {
            return None;
        }
        let dib = Dib::new(w, h).ok()?;
        unsafe {
            std::ptr::write_bytes(dib.bits, 0, (w * h) as usize);
            SetTextColor(dib.hdc, COLORREF(0x00FF_FFFF));
            SetBkMode(dib.hdc, TRANSPARENT);
            for run in &layout.runs {
                let old = SelectObject(dib.hdc, self.fonts.get(run.font).into());
                let _ = TextOutW(dib.hdc, run.x, layout.baseline - run.ascent, &run.text);
                SelectObject(dib.hdc, old);
            }
            let _ = GdiFlush();
            let src = std::slice::from_raw_parts(dib.bits, (w * h) as usize);
            let cov = src
                .iter()
                .map(|p| {
                    let b = *p & 0xFF;
                    let g = (*p >> 8) & 0xFF;
                    let r = (*p >> 16) & 0xFF;
                    ((r + g + b) / 3) as u8
                })
                .collect();
            Some(Glyphs { w, h, cov })
        }
    }
}

impl Drop for TextRenderer {
    fn drop(&mut self) {
        if !self.hdc.is_invalid() {
            unsafe { let _ = DeleteDC(self.hdc); }
        }
    }
}

#[cfg(test)]
mod rendering_tests {
    use super::*;

    #[test]
    fn rectangles_clip_both_canvases_and_preserve_premultiplied_alpha() {
        let mut dst = Canvas::new();
        dst.resize(4, 2);
        dst.fill_rect(-1, -1, 5, 3, WHITE);
        dst.fill_rect(1, 1, i32::MAX, 1, Color::rgb(1, 2, 3));
        dst.fill_rect(0, 0, 4, 2, Color::rgba(0, 0, 0, 0));
        assert_eq!(&dst.px[4..], &[0xffffffff, 0xff010203, 0xff010203, 0xff010203]);
        let mut src = Canvas::new();
        src.resize(3, 1);
        src.px.copy_from_slice(&[0, 0xff123456, 0x80000000]);
        dst.blit_rect(&src, -1, -1, 5, 2, 0, -1);
        assert_eq!(&dst.px[..4], &[0xffffffff, 0xffffffff, 0xff123456, 0xff7f7f7f]);
        dst.blit_rect(&src, 0, 0, 4, 1, -1, 1);
        assert_eq!(&dst.px[4..], &[0xff123456, 0xff000001, 0xff010203, 0xff010203]);
    }

    #[test]
    fn area_gradient_uses_the_visible_peak_for_every_column() {
        let mut chart = Canvas::new();
        chart.resize(32, 16);
        chart.area_chart(0, 0, 32, 16, &[1.0, 0.5], WHITE, 1.0, 1.0);
        let alpha = |x: usize, y: usize| chart.px[y * 32 + x] >> 24;
        assert_eq!(alpha(1, 11), alpha(30, 11));
        assert!(alpha(1, 11) > alpha(1, 15));
        assert!(alpha(1, 15) > 0);
        assert_eq!(alpha(30, 2), 0);
    }
}

#[cfg(test)]
mod text_tests {
    use super::*;

    #[test]
    fn measurement_dc_is_lazy_and_reused_only_for_uncached_text() {
        let f = FontSpec { px: 14, weight: FW_NORMAL };
        let mut canvas = Canvas::new();
        canvas.resize(160, 32);
        canvas.fill_rect(0, 0, 10, 10, BLACK);
        assert_eq!(canvas.measure_text("", f), (0, 0));
        assert!(canvas.text.hdc.is_invalid());
        let size = canvas.draw_text("lazy DC 测试", 0, 0, f, WHITE);
        let dc = canvas.text.hdc;
        assert!(!dc.is_invalid() && size.0 > 0 && size.1 > 0);
        canvas.measure_text("another layout", f);
        assert_eq!(canvas.text.hdc, dc);

        let mut cached = Canvas::new();
        cached.resize(160, 32);
        assert_eq!(cached.draw_text("lazy DC 测试", 0, 0, f, WHITE), size);
        assert!(cached.text.hdc.is_invalid());
    }

    #[test]
    fn cached_layouts_distinguish_fonts_and_release_glyphs_at_the_limit() {
        let mut renderer = TextRenderer::new();
        let f = FontSpec { px: 12, weight: FW_NORMAL };
        let g = renderer.render("NET", f).unwrap();
        let cached = renderer.render("NET", f).unwrap();
        assert!(Rc::ptr_eq(&g, &cached));
        let emphasis = renderer.render("NET", FontSpec { weight: FW_SEMIBOLD, ..f }).unwrap();
        assert!(!Rc::ptr_eq(&g, &emphasis));
        assert!(Rc::ptr_eq(&g, &renderer.render("NET", f).unwrap()));
        let larger = renderer.render("NET", FontSpec { px: 18, ..f }).unwrap();
        assert!(!Rc::ptr_eq(&g, &larger));
        let mut cache = TextCache::default();
        let layout = Rc::new(TextLayout::default());
        let mask = Rc::new(Glyphs { w: 1, h: 1, cov: vec![255] });
        let old_mask = Rc::downgrade(&mask);
        assert!(layout.glyphs.set(Some(mask)).is_ok());
        let old = Rc::downgrade(&layout);
        cache.insert("test", f, layout);
        for i in 0..TEXT_CACHE_MAX {
            cache.insert(&i.to_string(), f, Rc::default());
        }
        assert_eq!(cache.count, 1);
        assert!(old.upgrade().is_none());
        assert!(old_mask.upgrade().is_none());
    }

    #[test]
    fn mixed_text_uses_the_same_runs_for_measurement_and_painting() {
        let mut renderer = TextRenderer::new();
        let f = FontSpec { px: 16, weight: FW_NORMAL };
        let text = "NET 下载：↓12.5 MiB/s";
        let layout = renderer.layout(text, f);
        let parts = [("NET ", LATIN), ("下载：↓", CHINESE), ("12.5 MiB/s", LATIN)];
        assert_eq!(layout.runs.len(), parts.len());
        let mut x = 0;
        for (run, (part, face)) in layout.runs.iter().zip(parts) {
            assert_eq!(run.font.face, face);
            assert_eq!(run.x, x);
            assert_eq!(String::from_utf16_lossy(&run.text), part);
            x += renderer.layout(part, f).w;
        }
        let glyphs = renderer.render(text, f).unwrap();
        assert_eq!((glyphs.w, glyphs.h), (x, layout.h));
        assert!(renderer.render("", f).is_none());
    }

    #[test]
    fn emphasis_preserves_mixed_text_runs_and_symbol_weights() {
        let mut renderer = TextRenderer::new();
        let spec = FontSpec { px: 16, weight: FW_SEMIBOLD };
        let layout = renderer.layout("CPU 处理器⚠", spec);
        assert_eq!(layout.runs.len(), 3);
        assert!(layout.runs[0].font.weight >= FW_SEMIBOLD);
        assert_eq!(layout.runs[1].font.weight, FW_BOLD);
        assert_eq!(layout.runs[2].font.weight, FW_NORMAL);
        let glyphs = renderer.render("CPU 处理器⚠", spec).unwrap();
        assert_eq!((glyphs.w, glyphs.h), (layout.w, layout.h));
    }

    #[test]
    #[ignore = "requires RobotoMono Nerd Font SemiBold and HarmonyOS Sans SC Bold"]
    fn installed_emphasis_uses_native_weights() {
        let mut renderer = TextRenderer::new();
        let hdc = renderer.measurement_dc().unwrap();
        let body = FontSpec { px: 20, weight: FW_NORMAL };
        let heading = FontSpec { weight: FW_SEMIBOLD, ..body };
        for (text, weight) in [("Processor 100%", FW_SEMIBOLD), ("处理器负载", FW_BOLD)] {
            let regular = renderer.render(text, body).unwrap();
            let bold = renderer.render(text, heading).unwrap();
            let ink = |g: &Glyphs| g.cov.iter().map(|&v| u64::from(v)).sum::<u64>();
            assert!(ink(&bold) > ink(&regular), "{text}");
            let key = renderer.layout(text, heading).runs[0].font;
            let mut raw = [0u8; 2];
            // The font file's OS/2 usWeightClass distinguishes a real weight from GDI synthesis.
            let read = unsafe {
                let old = SelectObject(hdc, renderer.fonts.get(key).into());
                let n = GetFontData(hdc, u32::from_le_bytes(*b"OS/2"), 4, Some(raw.as_mut_ptr().cast()), 2);
                SelectObject(hdc, old);
                n
            };
            assert_eq!(read, 2);
            assert_eq!(i32::from(u16::from_be_bytes(raw)), weight, "{}", key.face);
            println!("{text}: {} {weight}, width {} -> {}, ink {} -> {}", key.face, regular.w, bold.w, ink(&regular), ink(&bold));
        }
    }

    #[test]
    #[ignore = "requires the two preferred fonts installed locally"]
    fn installed_regular_faces() {
        let mut renderer = TextRenderer::new();
        let hdc = renderer.measurement_dc().unwrap();
        for (face, sample) in [(LATIN, "RW123"), (CHINESE, "读写↓↑→"), (SYMBOLS, "✕⚠")] {
            let font = renderer.fonts.get(FontKey { face, px: 12, weight: FW_NORMAL });
            let mut name = [0u16; 64];
            let mut metrics = TEXTMETRICW::default();
            let chars = wide(sample);
            let n = chars.len() - 1;
            let mut ids = vec![0u16; n];
            unsafe {
                let old = SelectObject(hdc, font.into());
                GetTextFaceW(hdc, Some(&mut name));
                let _ = GetTextMetricsW(hdc, &mut metrics);
                GetGlyphIndicesW(hdc, pcwstr(&chars), n as i32, ids.as_mut_ptr(), GGI_MARK_NONEXISTING_GLYPHS);
                SelectObject(hdc, old);
            }
            assert_eq!(String::from_utf16_lossy(&name).trim_end_matches('\0'), face);
            assert_eq!(metrics.tmWeight, FW_NORMAL);
            assert!(ids.iter().all(|&id| id != 0 && id != 0xffff), "{sample}: {ids:?}");
        }
    }
}

#[cfg(test)]
mod anim_bench {
    use super::*;

    /// `cargo test --release --bin winstats anim_frame_cost -- --ignored --nocapture`: the work
    /// of one battery-flow frame (restore, five bands, compose) on a canvas of the real size.
    #[test]
    #[ignore]
    fn anim_frame_cost() {
        let (w, h) = (1170, 300);
        let mut content = Canvas::new();
        content.resize(w, h);
        content.clear();
        content.fill_rect(0, 0, w, h, Color::rgba(0x20, 0x20, 0x20, 255));
        let _ = content.copy_region(0, 0, w, h);
        let mut window = Canvas::new();
        window.resize(w + 40, h + 40);
        window.clear();
        let wbg = window.copy_region(20, 20, w, h);
        let c = Color::rgba(0xFC, 0xB0, 0x40, 200);
        // like the diagram: one wide band in, four out
        let bands: [(f32, f32, (f32, f32), (f32, f32)); 5] = [
            (150.0, 495.0, (100.0, 200.0), (100.0, 200.0)),
            (630.0, 975.0, (110.0, 150.0), (20.0, 60.0)),
            (630.0, 975.0, (150.0, 155.0), (95.0, 100.0)),
            (630.0, 975.0, (155.0, 200.0), (160.0, 205.0)),
            (630.0, 975.0, (200.0, 260.0), (230.0, 290.0)),
        ];
        let n = 300;
        let (mut paint, mut compose) = (0.0f64, 0.0f64);
        for i in 0..n {
            let t0 = std::time::Instant::now();
            // the window under the bands copied back, the bands drawn straight onto it
            window.put_region(20, 20, w, h, &wbg);
            for (x0, x1, l, r) in bands {
                window.fill_ribbon(x0 + 20.0, x1 + 20.0, (l.0 + 20.0, l.1 + 20.0), (r.0 + 20.0, r.1 + 20.0), c, Some(((i as f32 * 0.01) % 1.0, 60.0, 0.55)));
            }
            let t1 = std::time::Instant::now();
            compose += t1.elapsed().as_secs_f64();
            paint += (t1 - t0).as_secs_f64();
        }
        let (p, c) = (paint * 1000.0 / n as f64, compose * 1000.0 / n as f64);
        println!("per frame: paint {p:.2} ms, compose {c:.2} ms; at 64 fps that is {:.1} % of one core", (p + c) * 64.0 / 10.0);
    }
}
