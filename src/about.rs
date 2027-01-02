//! About window with the logo, version, credits and license.

use crate::canvas::{Canvas, Color, FW_NORMAL, FW_SEMIBOLD, FontSpec};
use crate::util::{pcwstr, wide};
use crate::widgets::Theme;
use windows::Win32::Foundation::{HINSTANCE, HWND, RECT};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromWindow};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::UI::WindowsAndMessaging::*;

pub const NAME: &str = "winstats";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const AUTHOR: &str = "Oleksandr Zhabotynskyi";
const MODIFIED_BY: &str = concat!("Modified by Capri XXI, Revision ", env!("WINSTATS_REVISION"));

const W_DIP: f32 = 320.0;
const H_DIP: f32 = 260.0;

pub struct About {
    pub hwnd: HWND,
    canvas: Canvas,
    pub visible: bool,
    close: RECT,
}

impl About {
    pub fn new(hinstance: HINSTANCE, class: &str) -> Option<Self> {
        let cls = wide(class);
        let title = wide("About winstats");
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
        Some(Self { hwnd, canvas: Canvas::new(), visible: false, close: RECT::default() })
    }

    pub fn hide(&mut self) {
        if self.visible {
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }
            self.visible = false;
        }
    }

    pub fn click(&mut self, x: i32, y: i32) {
        let r = self.close;
        if x >= r.left && x < r.right && y >= r.top && y < r.bottom {
            self.hide();
        }
    }

    fn draw(&mut self, t: &Theme, light: bool) {
        let w = t.s(W_DIP);
        let h = t.s(H_DIP);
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
        self.close = RECT { left: cx - t.s(8.0), top: cy - t.s(8.0), right: cx + cw + t.s(8.0), bottom: cy + ch + t.s(8.0) };

        // logo: the executable's own icon
        let logo = t.s(64.0);
        let lx = (w - logo) / 2;
        let ly = t.s(26.0);
        if let Some(i) = crate::procicon::own_icon(logo) {
            self.canvas.draw_image(&i.px, i.w, i.h, lx, ly, logo, logo);
        }

        let mut y = ly + logo + t.s(16.0);
        let centred = |c: &mut Canvas, text: &str, f: FontSpec, col: Color, y: &mut i32| {
            let (tw, th) = c.measure_text(text, f);
            let x = (w - tw) / 2;
            c.draw_text(text, x, *y, f, col);
            *y += th;
        };

        centred(&mut self.canvas, NAME, FontSpec { px: t.s(20.0), weight: FW_SEMIBOLD }, t.text, &mut y);
        y += t.s(6.0);
        let lf = FontSpec { px: t.s(11.0), weight: FW_NORMAL };
        centred(&mut self.canvas, &crate::i18n::tf("about.version", &[("v", VERSION)]), lf, t.text, &mut y);
        y += t.s(8.0);
        centred(&mut self.canvas, &format!("\u{00A9} {AUTHOR} {}", year()), lf, t.dim, &mut y);
        y += t.s(4.0);
        centred(&mut self.canvas, MODIFIED_BY, lf, t.text, &mut y);
        y += t.s(4.0);
        let fonts = FontSpec { px: t.s(10.0), ..lf };
        centred(&mut self.canvas, &crate::i18n::t("about.fonts"), fonts, t.text, &mut y);
        y += t.s(10.0);
        centred(&mut self.canvas, &crate::i18n::t("about.license"), lf, t.dim, &mut y);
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

fn year() -> u16 {
    unsafe { GetLocalTime().wYear }
}

#[cfg(test)]
#[test]
#[ignore]
fn about_preview() {
    let mut about = About { hwnd: HWND::default(), canvas: Canvas::new(), visible: false, close: RECT::default() };
    let mut theme = crate::widgets::test_theme(crate::widgets::ColorMode::Accent);
    theme.scale = 1.5;
    theme.dim = Color::rgba(255, 255, 255, theme.style.dim_alpha(false));
    let out = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target/previews");
    std::fs::create_dir_all(&out).unwrap();
    for lang in ["zh", "en"] {
        crate::i18n::set_language(lang);
        about.draw(&theme, false);
        about.canvas.save_bmp(&out.join(format!("about_{lang}.bmp")), Color::rgb(40, 40, 40)).unwrap();
    }
}
