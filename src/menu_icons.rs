//! Monochrome menu icons on a 16 DIP grid. Half-pixel centres keep one-pixel
//! horizontal and vertical strokes crisp at 100% display scaling.

use crate::canvas::{Canvas, Color};
use crate::widgets::Kind;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Icon {
    Cpu, Gpu, Npu, Mem, Disk, Net, Battery,
    Gear, Strip, Power, Shield, Pulse, Info, Close, File, Reload,
    Labels, Accent, Outline, Font, ChartWidth, BarWidth, Processes, Position,
    Interval, ProcInterval, Theme, Style, Opacity, Temperature, Animation, Language,
}

enum Stroke {
    Path(&'static [(f32, f32)]),
    Circle(f32, f32, f32),
    Dot(f32, f32),
    /// Left, top, right, bottom and corner radius.
    Rect(f32, f32, f32, f32, f32),
}

impl Stroke {
    /// Distance to the centre line, with round caps at the ends of open paths.
    fn distance(&self, x: f32, y: f32) -> f32 {
        let length = |dx: f32, dy: f32| (dx * dx + dy * dy).sqrt();
        match *self {
            Self::Path(points) => {
                let mut best = f32::MAX;
                for &[(ax, ay), (bx, by)] in points.array_windows() {
                    let (dx, dy) = (bx - ax, by - ay);
                    let (px, py) = (x - ax, y - ay);
                    let t = ((px * dx + py * dy) / (dx * dx + dy * dy)).clamp(0.0, 1.0);
                    best = best.min((px - t * dx).powi(2) + (py - t * dy).powi(2));
                }
                best.sqrt()
            }
            Self::Circle(cx, cy, radius) => (length(x - cx, y - cy) - radius).abs(),
            Self::Dot(cx, cy) => length(x - cx, y - cy) - 0.3,
            Self::Rect(left, top, right, bottom, r) => {
                let dx = (left - x).max(x - right) + r;
                let dy = (top - y).max(y - bottom) + r;
                (length(dx.max(0.0), dy.max(0.0)) + dx.max(dy).min(0.0) - r).abs()
            }
        }
    }
}

impl Icon {
    pub const fn of(kind: Kind) -> Self {
        match kind {
            Kind::Cpu => Self::Cpu,
            Kind::Gpu => Self::Gpu,
            Kind::Npu => Self::Npu,
            Kind::Mem => Self::Mem,
            Kind::Disk => Self::Disk,
            Kind::Net => Self::Net,
            Kind::Battery => Self::Battery,
        }
    }

    /// Blend each covered pixel only once, including at the joints of translucent strokes.
    pub fn draw(self, c: &mut Canvas, x: i32, y: i32, size: i32, color: Color) {
        if size <= 0 || color.a == 0 {
            return;
        }
        let strokes = self.strokes();
        let scale = size as f32 / 16.0;
        let edge = (1.1 * scale).max(1.0) * 0.5 + 0.5;
        for py in y.max(0)..y.saturating_add(size).min(c.h) {
            let v = (py as f32 - y as f32 + 0.5) / scale;
            for px in x.max(0)..x.saturating_add(size).min(c.w) {
                let u = (px as f32 - x as f32 + 0.5) / scale;
                let d = strokes.iter().map(|s| s.distance(u, v)).fold(f32::MAX, f32::min);
                let coverage = edge - d * scale;
                if coverage > 0.0 {
                    c.fill_rect(px, py, 1, 1, color.alpha(coverage));
                }
            }
        }
    }

    fn strokes(self) -> &'static [Stroke] {
        use Stroke::{Circle, Dot, Path, Rect};
        match self {
            Self::Cpu => &[
                Rect(3.5, 3.5, 12.5, 12.5, 1.5),
                Path(&[(6.5, 1.5), (6.5, 3.5)]), Path(&[(9.5, 1.5), (9.5, 3.5)]),
                Path(&[(6.5, 12.5), (6.5, 14.5)]), Path(&[(9.5, 12.5), (9.5, 14.5)]),
                Path(&[(1.5, 6.5), (3.5, 6.5)]), Path(&[(1.5, 9.5), (3.5, 9.5)]),
                Path(&[(12.5, 6.5), (14.5, 6.5)]), Path(&[(12.5, 9.5), (14.5, 9.5)]),
            ],
            Self::Gpu => &[
                Rect(1.5, 3.5, 14.5, 11.5, 1.5), Circle(10.5, 7.5, 2.0),
                Path(&[(3.5, 6.5), (5.5, 6.5)]), Path(&[(3.5, 8.5), (5.5, 8.5)]),
                Path(&[(4.5, 11.5), (4.5, 13.5), (8.5, 13.5)]),
            ],
            Self::Npu => &[
                Rect(2.5, 2.5, 13.5, 13.5, 2.0),
                Path(&[(5.5, 10.5), (5.5, 5.5), (10.5, 10.5), (10.5, 5.5)]),
            ],
            Self::Mem => &[
                Rect(1.5, 4.5, 14.5, 10.5, 1.0),
                Path(&[(4.5, 6.5), (4.5, 8.5)]), Path(&[(8.0, 6.5), (8.0, 8.5)]), Path(&[(11.5, 6.5), (11.5, 8.5)]),
                Path(&[(3.5, 10.5), (3.5, 12.5)]), Path(&[(6.5, 10.5), (6.5, 12.5)]),
                Path(&[(9.5, 10.5), (9.5, 12.5)]), Path(&[(12.5, 10.5), (12.5, 12.5)]),
            ],
            Self::Disk => &[
                Rect(1.5, 3.5, 14.5, 12.5, 1.5), Path(&[(1.5, 8.5), (14.5, 8.5)]), Dot(11.5, 10.5),
            ],
            Self::Net => &[
                Circle(8.0, 8.0, 6.5), Path(&[(1.5, 7.5), (14.5, 7.5)]),
                Path(&[(8.0, 1.5), (6.0, 3.5), (5.0, 6.0), (5.0, 10.0), (6.0, 12.5), (8.0, 14.5)]),
                Path(&[(8.0, 1.5), (10.0, 3.5), (11.0, 6.0), (11.0, 10.0), (10.0, 12.5), (8.0, 14.5)]),
            ],
            Self::Battery => &[
                Rect(1.5, 4.5, 12.5, 11.5, 1.5), Path(&[(14.5, 6.5), (14.5, 9.5)]),
                Path(&[(3.5, 6.5), (3.5, 9.5)]), Path(&[(5.5, 6.5), (5.5, 9.5)]),
            ],
            Self::Gear => &[
                Circle(8.0, 8.0, 2.25),
                Path(&[
                    (6.5, 1.5), (9.5, 1.5), (10.0, 3.2), (11.2, 3.9), (13.0, 3.5), (14.3, 5.9),
                    (13.1, 7.2), (13.1, 8.8), (14.3, 10.1), (13.0, 12.5), (11.2, 12.1), (10.0, 12.8),
                    (9.5, 14.5), (6.5, 14.5), (6.0, 12.8), (4.8, 12.1), (3.0, 12.5), (1.7, 10.1),
                    (2.9, 8.8), (2.9, 7.2), (1.7, 5.9), (3.0, 3.5), (4.8, 3.9), (6.0, 3.2), (6.5, 1.5),
                ]),
            ],
            Self::Strip => &[
                Rect(1.5, 2.5, 14.5, 11.5, 1.5), Path(&[(5.5, 13.5), (10.5, 13.5)]), Path(&[(8.0, 11.5), (8.0, 13.5)]),
            ],
            Self::Shield => &[
                Path(&[(8.0, 1.5), (14.0, 3.5), (13.5, 9.0), (12.0, 11.5), (8.0, 14.5),
                    (4.0, 11.5), (2.5, 9.0), (2.0, 3.5), (8.0, 1.5)]),
                Path(&[(8.0, 1.5), (8.0, 14.5)]), Path(&[(2.5, 7.5), (13.5, 7.5)]),
            ],
            Self::Power => &[
                Path(&[(7.5, 1.5), (7.5, 7.5)]),
                Path(&[
                    (4.5, 3.8), (3.1, 5.2), (2.3, 7.2), (2.3, 9.3), (3.2, 11.5), (4.8, 13.0), (6.8, 13.8),
                    (9.0, 13.8), (11.0, 13.0), (12.6, 11.5), (13.5, 9.3), (13.5, 7.2), (12.7, 5.2), (11.3, 3.8),
                ]),
            ],
            Self::Pulse => &[
                Path(&[(1.5, 8.5), (4.5, 8.5), (6.5, 3.0), (9.5, 13.0), (11.5, 8.5), (14.5, 8.5)]),
            ],
            Self::Info => &[Circle(8.0, 8.0, 6.5), Dot(7.5, 5.0), Path(&[(7.5, 7.5), (7.5, 11.0)])],
            Self::Close => &[Path(&[(3.0, 3.0), (13.0, 13.0)]), Path(&[(13.0, 3.0), (3.0, 13.0)])],
            Self::File => &[
                Path(&[(3.5, 1.5), (9.0, 1.5), (12.5, 5.0), (12.5, 14.5), (3.5, 14.5), (3.5, 1.5)]),
                Path(&[(8.5, 2.0), (8.5, 5.5), (12.0, 5.5)]),
                Path(&[(5.5, 8.5), (10.5, 8.5)]), Path(&[(5.5, 11.5), (9.0, 11.5)]),
            ],
            Self::Reload => &[
                Path(&[(13.5, 2.0), (13.5, 6.0), (9.5, 6.0)]),
                Path(&[
                    (13.4, 5.8), (12.0, 3.9), (10.1, 2.8), (8.0, 2.4), (5.8, 2.8), (4.0, 4.0), (2.8, 5.8), (2.4, 8.0),
                    (2.8, 10.2), (4.0, 12.0), (5.8, 13.2), (8.0, 13.6), (10.2, 13.2), (12.0, 12.0), (13.4, 10.0),
                ]),
            ],
            Self::Labels => &[
                Path(&[(1.5, 2.5), (1.5, 8.0), (8.0, 14.5), (14.5, 8.0), (8.0, 1.5), (2.5, 1.5), (1.5, 2.5)]),
                Circle(5.0, 5.0, 1.0),
            ],
            Self::Accent => &[
                Path(&[
                    (8.0, 14.5), (5.5, 14.0), (3.4, 12.6), (2.0, 10.5), (1.5, 8.0), (2.0, 5.5), (3.4, 3.4), (5.5, 2.0),
                    (8.0, 1.5), (10.5, 2.0), (12.6, 3.4), (14.0, 5.5), (14.5, 8.0), (14.0, 9.5), (12.5, 10.5),
                    (10.0, 10.5), (9.0, 11.5), (9.5, 13.5), (9.0, 14.3), (8.0, 14.5),
                ]),
                Dot(4.5, 8.5), Dot(6.0, 5.5), Dot(9.0, 4.5), Dot(11.5, 7.0),
            ],
            Self::Outline => &[Rect(1.5, 2.5, 14.5, 13.5, 1.5), Rect(4.5, 5.5, 11.5, 10.5, 0.5)],
            Self::Font => &[
                Path(&[(1.5, 4.5), (1.5, 2.5), (10.5, 2.5), (10.5, 4.5)]),
                Path(&[(5.5, 2.5), (5.5, 13.5)]), Path(&[(3.5, 13.5), (7.5, 13.5)]),
                Path(&[(8.5, 7.5), (14.5, 7.5)]), Path(&[(11.5, 7.5), (11.5, 13.5)]),
            ],
            Self::ChartWidth => &[
                Path(&[(1.5, 3.5), (1.5, 12.5)]), Path(&[(14.5, 3.5), (14.5, 12.5)]),
                Path(&[(3.5, 9.5), (6.0, 6.0), (9.0, 10.0), (12.5, 5.5)]),
            ],
            Self::BarWidth => &[
                Rect(1.5, 7.5, 4.5, 13.5, 0.75), Rect(6.5, 2.5, 9.5, 13.5, 0.75), Rect(11.5, 5.5, 14.5, 13.5, 0.75),
            ],
            Self::Processes => &[
                Dot(2.5, 3.5), Dot(2.5, 7.5), Dot(2.5, 11.5),
                Path(&[(5.5, 3.5), (13.5, 3.5)]), Path(&[(5.5, 7.5), (13.5, 7.5)]), Path(&[(5.5, 11.5), (13.5, 11.5)]),
            ],
            Self::Position => &[
                Path(&[(1.5, 3.5), (1.5, 12.5)]), Path(&[(14.5, 3.5), (14.5, 12.5)]),
                Path(&[(6.0, 5.0), (3.5, 7.5), (6.0, 10.0)]), Path(&[(10.0, 5.0), (12.5, 7.5), (10.0, 10.0)]),
                Path(&[(3.5, 7.5), (12.5, 7.5)]),
            ],
            Self::Interval => &[Circle(8.0, 8.0, 6.5), Path(&[(7.5, 4.5), (7.5, 8.0), (10.5, 10.0)])],
            Self::ProcInterval => &[
                Circle(8.0, 9.0, 5.5), Path(&[(6.5, 1.5), (9.5, 1.5)]), Path(&[(12.0, 5.0), (13.5, 3.5)]),
                Path(&[(8.0, 9.0), (10.0, 6.5)]),
            ],
            Self::Theme => &[
                Circle(8.0, 8.0, 3.0),
                Path(&[(7.5, 1.5), (7.5, 3.0)]), Path(&[(7.5, 13.0), (7.5, 14.5)]),
                Path(&[(1.5, 7.5), (3.0, 7.5)]), Path(&[(13.0, 7.5), (14.5, 7.5)]),
                Path(&[(3.5, 3.5), (4.5, 4.5)]), Path(&[(11.5, 11.5), (12.5, 12.5)]),
                Path(&[(12.5, 3.5), (11.5, 4.5)]), Path(&[(4.5, 11.5), (3.5, 12.5)]),
            ],
            Self::Style => &[
                Rect(1.5, 1.5, 10.5, 6.5, 1.0), Path(&[(10.5, 3.5), (13.5, 3.5), (13.5, 8.5), (6.5, 8.5), (6.5, 10.5)]),
                Rect(5.5, 10.5, 7.5, 14.5, 1.0),
            ],
            Self::Opacity => &[
                Path(&[
                    (8.0, 1.5), (4.5, 6.0), (3.2, 8.3), (3.1, 10.5), (4.0, 12.5), (5.8, 14.0), (8.0, 14.5),
                    (10.2, 14.0), (12.0, 12.5), (12.9, 10.5), (12.8, 8.3), (11.5, 6.0), (8.0, 1.5),
                ]),
                Path(&[(5.5, 9.5), (5.8, 10.8), (6.8, 11.8)]),
            ],
            Self::Temperature => &[
                Path(&[
                    (4.5, 8.2), (4.5, 3.5), (5.0, 2.1), (6.5, 1.5), (8.0, 2.1), (8.5, 3.5), (8.5, 8.2),
                    (9.6, 9.4), (10.0, 11.0), (9.5, 12.8), (8.2, 14.0), (6.5, 14.5), (4.8, 14.0),
                    (3.5, 12.8), (3.0, 11.0), (3.4, 9.4), (4.5, 8.2),
                ]),
                Path(&[(6.5, 6.5), (6.5, 11.0)]), Dot(6.5, 11.0),
                Path(&[(11.5, 3.5), (13.5, 3.5)]), Path(&[(11.5, 6.5), (12.5, 6.5)]),
            ],
            Self::Animation => &[
                Path(&[(6.5, 2.5), (14.5, 8.0), (6.5, 13.5), (6.5, 2.5)]),
                Path(&[(2.5, 4.5), (4.5, 4.5)]), Path(&[(1.5, 7.5), (4.5, 7.5)]), Path(&[(2.5, 10.5), (4.5, 10.5)]),
            ],
            Self::Language => &[
                Path(&[(1.5, 3.5), (9.5, 3.5)]), Path(&[(5.5, 1.5), (5.5, 3.5)]),
                Path(&[(8.0, 3.5), (7.0, 6.5), (5.0, 9.0), (1.5, 11.5)]),
                Path(&[(3.5, 6.0), (5.0, 8.5), (7.0, 10.0)]),
                Path(&[(8.0, 14.0), (11.5, 6.5), (14.5, 14.0)]), Path(&[(9.5, 11.5), (13.5, 11.5)]),
            ],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Icon::*;

    #[test]
    fn icons_are_distinct_and_respect_bounds_and_opacity() {
        let icons = [
            Cpu, Gpu, Npu, Mem, Disk, Net, Battery, Gear, Strip, Power, Shield, Pulse, Info, Close, File, Reload,
            Labels, Accent, Outline, Font, ChartWidth, BarWidth, Processes, Position, Interval, ProcInterval,
            Theme, Style, Opacity, Temperature, Animation, Language,
        ];
        let color = Color::rgba(100, 160, 240, 150);
        let mut canvas = Canvas::new();
        for size in [16, 20, 24, 32] {
            let mut seen = std::collections::HashSet::new();
            canvas.resize(size + 2, size + 2);
            for icon in icons {
                canvas.clear();
                icon.draw(&mut canvas, 1, 1, size, color);
                let pixels = canvas.copy_region(0, 0, canvas.w, canvas.h);
                let alpha = |v: &u32| v >> 24;
                assert!(pixels.iter().map(alpha).any(|a| a > 100), "{icon:?} at {size}");
                for (i, a) in pixels.iter().map(alpha).enumerate() {
                    let (x, y) = (i as i32 % canvas.w, i as i32 / canvas.w);
                    assert!(a <= color.a as u32);
                    if x == 0 || y == 0 || x > size || y > size {
                        assert_eq!(a, 0, "{icon:?} at {size}");
                    }
                }
                assert!(seen.insert(pixels), "duplicate {icon:?} at {size}");
            }
        }
    }
}
