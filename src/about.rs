//! About window with the logo, version, credits and license.

use crate::canvas::{Canvas, Color, FW_NORMAL, FW_SEMIBOLD, FontSpec};
use crate::util::{pcwstr, wide};
use crate::widgets::Theme;
use windows::Win32::Foundation::{HINSTANCE, HWND, RECT};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromWindow};
use windows::Win32::UI::WindowsAndMessaging::*;

const NAME: &str = env!("WINSTATS_PRODUCT_NAME");
const CREDIT: &str = concat!(env!("WINSTATS_CREDIT"), " · ");
const REPOSITORY: &str = env!("CARGO_PKG_REPOSITORY");
const UPSTREAM: &str = "https://github.com/mgvs/winstats";
const MIT: &str = concat!(env!("CARGO_PKG_REPOSITORY"), "/blob/main/LICENSE");
const ROBOTO: &str = concat!(env!("CARGO_PKG_REPOSITORY"), "/blob/main/3rd/RobotoMonoNerdFont/LICENSE.txt");
const HARMONY: &str = concat!(env!("CARGO_PKG_REPOSITORY"), "/blob/main/3rd/HarmonyOS_Sans_SC/LICENSE.txt");
const GLYPHS: &str = "https://github.com/ryanoasis/nerd-fonts/blob/v3.4.0/license-audit.md#glyphicon-sources";
const SEGOE: &str = "https://learn.microsoft.com/en-us/typography/font-list/segoe-ui-symbol#licensing-and-redistribution-info";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Close,
    Open(&'static str),
}

pub struct About {
    pub hwnd: HWND,
    canvas: Canvas,
    pub visible: bool,
    targets: Vec<(RECT, Action)>,
}

impl About {
    pub fn new(hinstance: HINSTANCE, class: &str) -> Option<Self> {
        let cls = wide(class);
        let title = wide(&format!("About {NAME}"));
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                pcwstr(&cls),
                pcwstr(&title),
                WS_POPUP,
                0,
                0,
                10,
                10,
                None,
                None,
                Some(hinstance),
                None,
            )
            .ok()?
        };
        Some(Self::from_hwnd(hwnd))
    }

    fn from_hwnd(hwnd: HWND) -> Self {
        Self { hwnd, canvas: Canvas::new(), visible: false, targets: Vec::new() }
    }

    pub fn hide(&mut self) {
        if self.visible {
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }
            self.visible = false;
        }
    }

    pub fn target(&self, x: i32, y: i32) -> Option<Action> {
        if !self.visible { return None; }
        self.targets.iter().find_map(|(r, action)| {
            (x >= r.left && x < r.right && y >= r.top && y < r.bottom).then_some(*action)
        })
    }

    fn draw(&mut self, t: &Theme, light: bool) {
        use crate::i18n::{t as tr, tf};
        let logo = t.s(64.0);
        let ly = t.s(26.0);
        let title = FontSpec { px: t.s(20.0), weight: FW_SEMIBOLD };
        let body = FontSpec { px: t.s(11.0), weight: FW_NORMAL };
        let credit = FontSpec { px: t.s(12.0), ..body };
        let small = FontSpec { px: t.s(10.0), ..body };
        let version = tf("about.version", &[("v", env!("CARGO_PKG_VERSION"))]);
        let repo = tr("about.repository");
        let thanks = tr("about.thanks");
        let fonts = tr("about.fonts");
        let symbols = tr("about.symbols");
        let license = tr("about.license");

        // Only the labels are translated. Every URL is fixed at compile time.
        let rows = [
            (14., title, t.text, &[(NAME, None)][..]),
            (4., body, t.text, &[(&version, None)]),
            (12., credit, t.text, &[(CREDIT, None), (&repo, Some(REPOSITORY))]),
            (4., small, t.dim, &[(&thanks, None), ("mgvs/winstats", Some(UPSTREAM))]),
            (14., body, t.text, &[
                (&fonts, None), ("RobotoMono Nerd Font", Some(ROBOTO)), (" · ", None), ("HarmonyOS Sans SC", Some(HARMONY)),
            ]),
            (5., body, t.text, &[
                (&symbols, None), ("Nerd Fonts", Some(GLYPHS)), (" · ", None), ("Segoe UI Symbol", Some(SEGOE)),
            ]),
            (13., body, t.dim, &[(&license, Some(MIT))]),
        ];
        let mut w = t.s(320.0);
        let mut y = ly + logo;
        let rows = rows.map(|(gap, font, color, parts)| {
            let (width, height) = parts.iter().fold((0, 0), |(width, height), (text, _)| {
                let (tw, th) = self.canvas.measure_text(text, font);
                (width + tw, height.max(th))
            });
            w = w.max(width + 2 * t.s(18.0));
            let top = y + t.s(gap);
            y = top + height;
            (top, width, height, font, color, parts)
        });
        let h = y + t.s(22.0);
        self.targets.clear();
        self.canvas.resize(w, h);
        self.canvas.clear();

        let bg = if light { Color::rgba(0xF9, 0xF9, 0xF9, 250) } else { Color::rgba(0x20, 0x20, 0x20, 250) };
        let r = t.s(10.0) as f32;
        self.canvas.fill_round_rect(0, 0, w, h, r, bg);
        self.canvas.stroke_round_rect_r(0, 0, w, h, r, t.dim.alpha(0.35));

        // close button
        let cf = FontSpec { px: t.s(13.0), weight: FW_NORMAL };
        let (cw, ch) = self.canvas.measure_text("\u{2715}", cf);
        let cx = w - t.s(14.0) - cw;
        let cy = t.s(10.0);
        self.canvas.draw_text("\u{2715}", cx, cy, cf, t.dim);
        let pad = t.s(8.0);
        self.targets.push((RECT { left: cx - pad, top: cy - pad, right: cx + cw + pad, bottom: cy + ch + pad }, Action::Close));

        // logo: the executable's own icon
        let lx = (w - logo) / 2;
        if let Some(i) = crate::procicon::own_icon(logo) {
            self.canvas.draw_image(&i.px, i.w, i.h, lx, ly, logo, logo);
        }

        let stroke = t.s(0.75);
        for (top, width, height, font, color, parts) in rows {
            let mut x = (w - width) / 2;
            for &(text, url) in parts {
                let (tw, th) = self.canvas.measure_text(text, font);
                self.canvas.draw_text(text, x, top + (height - th) / 2, font, color);
                if let Some(url) = url {
                    let bottom = top + height;
                    self.canvas.fill_rect(x, bottom - stroke, tw, stroke, color.alpha(0.65));
                    self.targets.push((RECT { left: x, top, right: x + tw, bottom }, Action::Open(url)));
                }
                x += tw;
            }
        }
    }

    pub fn show(&mut self, t: &Theme, light: bool) {
        self.draw(t, light);
        let (w, h) = (self.canvas.w, self.canvas.h);
        // in the corner by the taskbar of the primary monitor, where the popups open: the work
        // area leaves the taskbar out, so its edge that differs from the monitor's is the taskbar
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let (mon, work) = unsafe {
            let hm = MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTOPRIMARY);
            let _ = GetMonitorInfoW(hm, &mut mi);
            (mi.rcMonitor, mi.rcWork)
        };
        let margin = t.s(8.0);
        let x = if work.left > mon.left { work.left + margin } else { work.right - w - margin };
        let yy = if work.top > mon.top { work.top + margin } else { work.bottom - h - margin };
        unsafe {
            let _ = SetWindowPos(self.hwnd, Some(HWND_TOPMOST), x, yy, w, h, SWP_SHOWWINDOW);
            if let Err(e) = self.canvas.present_at(self.hwnd, x, yy) {
                crate::log!("about UpdateLayeredWindow failed: {e}");
            }
            let _ = SetForegroundWindow(self.hwnd);
        }
        self.visible = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::widgets::{ColorMode, test_theme};

    #[test]
    fn links_follow_text_across_languages_and_dpi() {
        let mut about = About::from_hwnd(HWND::default());
        let mut theme = test_theme(ColorMode::Accent);
        let expected = [REPOSITORY, UPSTREAM, ROBOTO, HARMONY, GLYPHS, SEGOE, MIT];
        for lang in ["zh", "en"] {
            crate::i18n::set_language(lang);
            for scale in [1.0, 1.25, 1.5, 1.75, 2.0, 3.0] {
                theme.scale = scale;
                about.draw(&theme, false);
                about.visible = true;
                let actions = std::iter::once(Action::Close).chain(expected.map(Action::Open));
                assert!(about.targets.iter().map(|&(_, action)| action).eq(actions));
                for &(r, action) in &about.targets {
                    assert!(0 <= r.left && r.left < r.right && r.right <= about.canvas.w);
                    assert!(0 <= r.top && r.top < r.bottom && r.bottom <= about.canvas.h);
                    let y = (r.top + r.bottom) / 2;
                    assert_eq!(about.target(r.left, y), Some(action));
                    assert_eq!(about.target(r.right - 1, y), Some(action));
                    assert_eq!(about.target(r.left - 1, y), None);
                    assert_eq!(about.target(r.right, y), None);
                }
                about.visible = false;
                let (r, _) = about.targets[1];
                assert_eq!(about.target(r.left, r.top), None);
            }
        }
    }

    #[test]
    #[ignore]
    fn about_preview() {
        let mut about = About::from_hwnd(HWND::default());
        let mut theme = test_theme(ColorMode::Accent);
        let out = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target/previews");
        std::fs::create_dir_all(&out).unwrap();
        for (light, scale, suffix) in [(false, 1.5, ""), (true, 1.0, "_light")] {
            let ink = if light { 0x1B } else { 255 };
            theme.scale = scale;
            theme.light = light;
            theme.text = Color::rgb(ink, ink, ink);
            theme.dim = Color::rgba(ink, ink, ink, theme.style.dim_alpha(light));
            for lang in ["zh", "en"] {
                crate::i18n::set_language(lang);
                about.draw(&theme, light);
                let path = out.join(format!("about_{lang}{suffix}.bmp"));
                about.canvas.save_bmp(&path, if light { crate::canvas::WHITE } else { Color::rgb(40, 40, 40) }).unwrap();
            }
        }
    }
}
