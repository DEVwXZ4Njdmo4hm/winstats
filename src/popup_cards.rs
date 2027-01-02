//! Shared popup components in the battery popup's card language.

use super::{Action, Hit, Ui};
use crate::canvas::{Canvas, Color, FW_NORMAL, FW_SEMIBOLD};
use crate::widgets::Theme;

/// A strip of buttons, the chosen one raised: (label, chosen, action, tooltip). A button without
/// an action shows a state that cannot be chosen here.
pub(super) fn segmented(ui: &mut Ui, items: &[(String, bool, Option<Action>, String)]) {
    let normal = ui.font(10.0, FW_NORMAL);
    let selected = ui.font(10.0, FW_SEMIBOLD);
    let edge = ui.t.s(2.0);
    let h = ui.t.s(26.0);
    let texts: Vec<i32> = items.iter().map(|i| ui.c.measure_text(&i.0, if i.1 { selected } else { normal }).0).collect();
    let n = items.len().max(1) as i32;
    // roomy, but never wider than the column
    let free = ui.w - edge * (n + 1) - texts.iter().sum::<i32>();
    let pad = (free / (2 * n)).clamp(ui.t.s(3.0), ui.t.s(12.0));
    let total = texts.iter().sum::<i32>() + pad * 2 * n + edge * (n + 1);
    let (top, r) = (ui.y, ui.t.s(3.0) as f32);
    ui.c.fill_round_rect(ui.x0, top, total, h, ui.t.s(4.0) as f32, ui.t.text.alpha(0.07));
    let mut x = ui.x0 + edge;
    for ((label, on, action, tip), tw) in items.iter().zip(texts) {
        let w = tw + pad * 2;
        if *on {
            ui.c.fill_round_rect(x, top + edge, w, h - edge * 2, r, if ui.t.light { Color::rgb(255, 255, 255) } else { Color::rgba(255, 255, 255, 38) });
            ui.c.stroke_round_rect_r(x, top + edge, w, h - edge * 2, r, ui.t.text.alpha(0.13));
        } else if action.is_some() && ui.over(x, top, w, h) {
            ui.c.fill_round_rect(x, top + edge, w, h - edge * 2, r, ui.t.text.alpha(0.05));
        }
        let f = if *on { selected } else { normal };
        let th = ui.c.measure_text(label, f).1;
        ui.c.draw_text(label, x + pad, top + (h - th) / 2, f, if *on { ui.t.text } else { ui.t.dim });
        if let Some(a) = action {
            ui.hits.push(Hit { x, y: top, w, h, action: a.clone() });
        }
        if !tip.is_empty() {
            ui.tips.push(super::Tip { ax: None, x, y: top, w, h, font: ui.font(super::CAPTION_DIP, FW_NORMAL), text: tip.clone() });
        }
        x += w + edge;
    }
    ui.y = top + h + ui.t.s(6.0);
}

/// Black or white, whichever reads on `c`.
pub fn on_color(c: Color) -> Color {
    let lum = (0.2126 * c.r as f32 + 0.7152 * c.g as f32 + 0.0722 * c.b as f32) / 255.0;
    if lum > 0.55 { Color::rgb(0, 0, 0) } else { Color::rgb(255, 255, 255) }
}

/// A Windows 11 toggle switch, 40 x 20.
pub fn switch(c: &mut Canvas, t: &Theme, x: i32, y: i32, on: bool, hover: bool) {
    let (w, h) = (t.s(40.0), t.s(20.0));
    let r = h as f32 / 2.0;
    let knob = t.s(if hover { 7.0 } else { 6.0 }) as f32;
    let cy = y as f32 + r;
    if on {
        c.fill_round_rect(x, y, w, h, r, if hover { t.accent.alpha(0.9) } else { t.accent });
        c.fill_circle((x + w) as f32 - r, cy, knob, on_color(t.accent));
    } else {
        c.fill_round_rect(x, y, w, h, r, t.text.alpha(if hover { 0.06 } else { 0.02 }));
        c.stroke_round_rect_r(x, y, w, h, r, t.text.alpha(0.55));
        c.fill_circle(x as f32 + r, cy, knob, t.text.alpha(0.6));
    }
}

#[cfg(test)]
mod style_tests {
    use super::super::{PAD_DIP, WIDTH_DIP};
    use crate::metrics::net::NetIface;

    #[test]
    #[ignore]
    fn memory_fold_preview() {
        use super::super::{Canvas, Color, Kind, MetricsData, Ui, memory_rows};
        let gib = |n: f64| (n * (1u64 << 30) as f64) as u64;
        let mut m = MetricsData { mem_ecc: crate::metrics::smbios::hardware_info().mem_ecc, ..Default::default() };
        m.mem.pct = 0.61;
        m.mem.used = gib(38.9);
        m.mem.total = m.mem.used + gib(24.9);
        m.mem.commit_used = gib(64.4);
        m.mem.commit_total = gib(69.8);
        m.sys.pagefile_used = 145 << 20;
        m.sys.pagefile_total = 6 << 30;
        m.sys.hw_reserved = 243 << 20;
        let expanded = ["more:mem".to_owned()].into();
        let flipped = ["mem.committed".to_owned()].into();
        let out = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target/previews");
        std::fs::create_dir_all(&out).unwrap();
        for (lang, light) in [("en", false), ("zh", true)] {
            crate::i18n::set_language(lang);
            let mut t = crate::widgets::test_theme(crate::widgets::ColorMode::Accent);
            t.style = crate::style::Style::Windows;
            t.scale = 1.25;
            t.light = light;
            let ink = if light { 0x1B } else { 0xFF };
            t.text = Color::rgb(ink, ink, ink);
            t.dim = Color::rgba(ink, ink, ink, t.style.dim_alpha(light));
            let pad = t.s(PAD_DIP);
            let w = t.s(WIDTH_DIP) - 2 * pad;
            let mut c = Canvas::new();
            c.resize(w, t.s(320.0));
            let (mut icons, mut locks, mut frozen) = (Default::default(), Vec::new(), None);
            let mut ui = Ui::new(&mut c, &t, w, &mut icons, &mut locks, &mut frozen, &expanded, &flipped, &[]);
            ui.kind = Kind::Mem;
            memory_rows(&mut ui, &m);
            ui.fold_card("more:mem");
            let h = ui.y;
            let mut card = Canvas::new();
            card.resize(w + 2 * pad, h + 2 * pad);
            card.blit_rect(&c, 0, 0, w, h, pad, pad);
            card.save_bmp(&out.join(format!("memory_fold_{lang}.bmp")), t.style.popup_fill(light).unwrap().0).unwrap();
        }
        crate::i18n::set_language("en");
    }

    #[test]
    #[ignore]
    fn rate_chart_preview() {
        use super::super::{Canvas, Color, Kind, MetricsData, Ui};
        crate::i18n::set_language("en");
        let mut t = crate::widgets::test_theme(crate::widgets::ColorMode::Accent);
        t.scale = 1.25;
        t.light = false;
        let mb = 1024.0 * 1024.0;
        let mut data = MetricsData {
            disk_read: 1.2 * mb, disk_write: 3.4 * mb, net_rx: 2.8 * mb, net_tx: 0.6 * mb,
            ..Default::default()
        };
        for i in 0..240 {
            let peak = i < 100 && i % 3 != 1;
            let base = ((i * 13) % 17) as f32 / 17.0;
            data.disk_history.push_back((base * 4.0e6, if peak { (83.2 * mb) as f32 } else { base * 7.0e6 }));
            data.net_history.push_back((if peak { 24.0e6 } else { base * 3.0e6 }, base * 1.5e6));
        }
        let pad = t.s(PAD_DIP);
        let w = t.s(WIDTH_DIP) - 2 * pad;
        let mut c = Canvas::new();
        c.resize(w, t.s(400.0));
        let (mut icons, mut locks, mut frozen) = (Default::default(), Vec::new(), None);
        let none = std::collections::HashSet::new();
        let mut ui = Ui::new(&mut c, &t, w, &mut icons, &mut locks, &mut frozen, &none, &none, &[]);
        for kind in [Kind::Disk, Kind::Net] {
            ui.kind = kind;
            ui.rates(&data, kind == Kind::Net);
        }
        let h = ui.y;
        let mut sheet = Canvas::new();
        sheet.resize(w + 2 * pad, h + 2 * pad);
        sheet.blit_rect(&c, 0, 0, w, h, pad, pad);
        let out = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target/previews");
        std::fs::create_dir_all(&out).unwrap();
        sheet.save_bmp(&out.join("rate_charts.bmp"), Color::rgb(28, 28, 28)).unwrap();
    }

    fn disconnected_adapter() -> NetIface {
        NetIface {
            luid: 2, guid: Default::default(), alias: "Ethernet 2".into(),
            description: String::new(), kind: "Ethernet", up: false, enabled: true,
            rx_bps: 0.0, tx_bps: 0.0, ip: "169.254.12.34/16".into(),
            ssid: String::new(), wifi: String::new(), mac: "02:00:00:00:00:08".into(),
            speed: 0,
        }
    }

    #[test]
    fn interface_addresses_follow_link_state_not_graph_selection() {
        use super::super::{Action, Canvas, MetricsData, Ui, interfaces};
        let mut data = MetricsData { net_ifaces: vec![disconnected_adapter()], ..Default::default() };
        let mut canvas = Canvas::new();
        canvas.resize(272, 320);
        let theme = crate::widgets::test_theme(crate::widgets::ColorMode::Accent);
        let (mut icons, mut locks, mut frozen) = (Default::default(), Vec::new(), None);
        let none = std::collections::HashSet::new();
        let mut offline_height = None;
        for (up, enabled) in [(false, true), (true, false), (true, true), (false, false)] {
            data.net_ifaces[0].up = up;
            data.net_ifaces[0].enabled = enabled;
            canvas.clear();
            let mut ui = Ui::new(&mut canvas, &theme, 272, &mut icons, &mut locks, &mut frozen, &none, &none, &[]);
            interfaces(&mut ui, &data);
            assert!(matches!(&ui.hits.last().unwrap().action, Action::ToggleNet(alias) if alias == "Ethernet 2"));
            let toggle = ui.hits.last().unwrap();
            assert_eq!(ui.y - toggle.y - toggle.h, theme.s(super::super::CARD_GAP_DIP));
            let copies: Vec<_> = ui.hits.iter().filter_map(|hit| match &hit.action {
                Action::Copy(value) => Some(value.as_str()),
                _ => None,
            }).collect();
            if up {
                assert_eq!(copies, ["169.254.12.34", "02:00:00:00:00:08"]);
                assert!(ui.y > offline_height.unwrap());
            } else {
                assert!(copies.is_empty());
                assert_eq!(ui.y, *offline_height.get_or_insert(ui.y));
            }
        }
    }

    /// Render both unit and ordering options from synthetic traffic, without sampling processes.
    #[test]
    #[ignore]
    fn network_process_preview() {
        use super::super::{Kind, MetricsData, NetStatus, ProcInfo};
        let rows = [
            ("browser.exe", 24_900_000.0, 1_540_000.0),
            ("长名称示例-background-service.exe", 520_000.0, 2_500_000.0),
            ("sync.exe", 64.0, 422_000.0),
            ("editor.exe", 40_000.0, 0.0),
        ];
        let mut data = MetricsData {
            net_iface: "Ethernet".to_owned(), net_ip: "192.0.2.7".to_owned(),
            net_rx: rows.iter().map(|r| r.1).sum(), net_tx: rows.iter().map(|r| r.2).sum(),
            net_history: (0..100).map(|i| (8e6 + ((i * 13) % 17) as f32 * 1.1e6, (i % 7) as f32 * 610_000.0)).collect(),
            net_total_rx: 7_554_100_000, net_total_tx: 3_856_312_000,
            net_process_status: NetStatus::Ready, top_n: rows.len(),
            top_net: rows.iter().map(|&(name, net_rx, net_tx)| ProcInfo {
                pid: 0, create_time: 0, name: name.into(), net_rx, net_tx,
                cpu: 0.0, mem: 0, io: 0.0, gpu: 0.0, vram: 0, system: false,
            }).collect(),
            ..Default::default()
        };
        data.net_ifaces.push(NetIface {
            luid: 1, guid: Default::default(), alias: data.net_iface.clone(),
            description: String::new(), kind: "Ethernet", up: true, enabled: true,
            rx_bps: data.net_rx, tx_bps: data.net_tx, ip: format!("{}/24", data.net_ip),
            ssid: String::new(), wifi: String::new(), mac: "02:00:00:00:00:07".into(),
            speed: 1_000_000_000,
        });
        data.net_ifaces.push(disconnected_adapter());
        for (luid, kind) in [(3, "Wi-Fi"), (4, "Mobile")] {
            data.net_ifaces.push(NetIface { luid, kind, alias: kind.into(), ..disconnected_adapter() });
        }
        preview_card(Kind::Net, &data, "net_process");
        data.net_process_status = NetStatus::AccessDenied;
        preview_card(Kind::Net, &data, "net_denied");
    }

    #[test]
    #[ignore = "requires RobotoMono Nerd Font with the not-equal-variant icon"]
    fn disconnected_icon_fits_at_common_display_scales() {
        use super::super::{Canvas, Ui, disconnected_interface};
        let mut canvas = Canvas::new();
        let mut theme = crate::widgets::test_theme(crate::widgets::ColorMode::Accent);
        let (mut icons, mut locks, mut frozen) = (Default::default(), Vec::new(), None);
        let none = std::collections::HashSet::new();
        for dpi in [96, 120, 144, 168, 192, 240, 288] {
            theme.scale = dpi as f32 / 96.0;
            let side = theme.s(14.0);
            let width = theme.s(260.0);
            canvas.resize(width, theme.s(40.0));
            let mut ui = Ui::new(&mut canvas, &theme, width, &mut icons, &mut locks, &mut frozen, &none, &none, &[]);
            disconnected_interface(&mut ui, "Ethernet 2", true);
            let [tip] = ui.tips.as_slice() else { panic!("missing icon tooltip at {dpi} DPI") };
            assert_eq!((tip.x, tip.w, tip.h), (width - side, side, side));
            let ink = ui.c.copy_region(tip.x, tip.y, tip.w, tip.h);
            assert!(ink.iter().any(|pixel| *pixel != 0), "empty icon at {dpi} DPI");
        }
    }

    #[test]
    #[ignore = "renders installed system memory without any process names"]
    fn memory_ecc_preview() {
        use super::super::{Kind, MetricsData};
        use crate::metrics::smbios;
        let smbios::HardwareInfo { mem_modules: modules, mem_ecc, .. } = smbios::hardware_info();
        let mut data = MetricsData {
            mem_summary: smbios::summary(&modules), mem_channels: smbios::channels(&modules),
            mem_ecc, top_n: 1, ..Default::default()
        };
        data.mem.update();
        data.mem_history.push_back(data.mem.pct);
        preview_card(Kind::Mem, &data, "memory_ecc");
    }

    fn preview_card(kind: super::super::Kind, data: &super::super::MetricsData, filename: &str) {
        use super::super::{Canvas, Color, Kind, Ui, draw_kind};
        let out = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target/previews");
        std::fs::create_dir_all(&out).unwrap();
        for (lang, light) in [("en", false), ("zh", true)] {
            crate::i18n::set_language(lang);
            let mut t = crate::widgets::test_theme(crate::widgets::ColorMode::Accent);
            t.scale = 1.5;
            t.net_bits = light;
            t.net_upload_first = !light;
            t.light = light;
            if light {
                t.text = Color::rgb(27, 27, 27);
                t.dim = t.text.alpha(0.65);
            }
            let pad = t.s(PAD_DIP);
            let w = t.s(WIDTH_DIP) - 2 * pad;
            let mut c = Canvas::new();
            c.resize(w, t.s(800.0));
            let (mut icons, mut locks, mut frozen) = (Default::default(), Vec::new(), None);
            let none = std::collections::HashSet::new();
            let expanded = std::collections::HashSet::from(["more:mem".to_owned()]);
            let mut ui = Ui::new(&mut c, &t, w, &mut icons, &mut locks, &mut frozen, &expanded, &none, &[]);
            draw_kind(&mut ui, kind, data);
            if kind == Kind::Net {
                let expected = if lang == "zh" { "未连接" } else { "disconnected" };
                let tips: Vec<_> = ui.tips.iter().filter(|tip| tip.text == expected).collect();
                assert_eq!(tips.len(), data.net_ifaces.iter().filter(|i| !i.up).count());
                for tip in tips {
                    let y = tip.y + tip.h / 2;
                    assert!(tip.contains(tip.x + tip.w / 2, y));
                    assert!(tip.x > w / 2 && !tip.contains(tip.x - 1, y));
                    assert!(!tip.contains(tip.x + tip.w, y));
                    assert_eq!((tip.w, tip.h), (t.s(14.0), t.s(14.0)));
                }
            }
            if kind == Kind::Mem {
                assert_eq!(ui.frows.iter().any(|r| r.key == "mem.ecc"), data.mem_ecc.is_some());
            }
            let used = ui.y;
            let mut card = Canvas::new();
            card.resize(w + 2 * pad, used + 2 * pad);
            card.blit_rect(&c, 0, 0, w, used, pad, pad);
            let bg = if light { Color::rgb(248, 248, 248) } else { Color::rgb(28, 28, 28) };
            card.save_bmp(&out.join(format!("{filename}_{lang}.bmp")), bg).unwrap();
        }
        crate::i18n::set_language("en");
    }

    /// `cargo test style_previews -- --ignored`: the battery and CPU popups in every style,
    /// composited over a light-grey acrylic like the one the system material shows over a
    /// bright wallpaper, to target/previews/style_*.bmp.
    #[test]
    #[ignore]
    fn style_previews() {
        use super::super::{battery_view, draw_cpu, Ui};
        use crate::canvas::{Canvas, Color};
        use crate::metrics::power::{Cell, MeterChannel, MeterRole, Telemetry};
        use crate::style::{Style, STYLES};
        use crate::widgets::{ColorMode, Theme};
        use std::sync::Arc;
        let out = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target").join("previews");
        std::fs::create_dir_all(&out).unwrap();
        crate::i18n::set_language("en");
        let mut m = crate::metrics::Metrics::new(8, &[], &[]);
        m.begin_details();
        for _ in 0..3 {
            std::thread::sleep(std::time::Duration::from_millis(1100));
            m.update(true);
        }
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
        m.data.power_tel = Some(Arc::new(Telemetry {
            at_unix: now,
            level: Some(0.92),
            on_ac: Some(true),
            cells: vec![Cell { name: "Battery".into(), manufacturer: "Example".into(), chemistry: "LIon".into(), capacity_mwh: Some(66_300), full_mwh: Some(71_916), design_mwh: Some(75_076), voltage_mv: Some(17_580), rate_mw: Some(16_640), cycles: Some(16), charging: true, ..Default::default() }],
            meters: vec![MeterChannel { name: "RAPL_Package0_PKG".into(), watts: 14.73, role: MeterRole::CpuPackage }],
            estimate: Some((19.4, Some(1.1))),
            ..Default::default()
        }));
        m.data.battery = Some(crate::metrics::battery::Battery { level: 0.92, charging: true, on_ac: true, remaining_secs: None });
        let mut sheet: Vec<Canvas> = Vec::new();
        for (value, _) in STYLES {
            let style = Style::from_config(value);
            for light in [false, true] {
                if light && style != Style::Windows {
                    continue;
                }
                let (text, dim) = if light { (Color::rgb(0x1B, 0x1B, 0x1B), Color::rgba(0x1B, 0x1B, 0x1B, style.dim_alpha(true))) } else { (Color::rgb(255, 255, 255), Color::rgba(255, 255, 255, style.dim_alpha(false))) };
                let mut modes = [ColorMode::Accent; crate::widgets::MODULE_COUNT];
                if style.mono() {
                    modes = [ColorMode::Mono; crate::widgets::MODULE_COUNT];
                } else if let Some(c) = style.module_colors(light) {
                    for i in 0..crate::widgets::MODULE_COUNT {
                        modes[i] = ColorMode::Fixed(c[i]);
                    }
                }
                let accent = if style.system_accent() { crate::util::system_accent_for(light).unwrap() } else { crate::widgets::named_color("blue").unwrap() };
                let theme = Theme {
                    text, dim, accent, outline: None, light, scale: 1.25, inner_h: 20, labels: true, font_scale: 1.3, split_pe: true, chart_w: 34.0, bar_w: 3.0,
                    modes, net_rx: true, net_tx: true, net_bits: false, net_upload_first: true, temp_f: false, animate: true, battery_hours: 6, style, battery_view: Default::default(),
                };
                for kind in 0..2 {
                    let pad = theme.s(PAD_DIP);
                    let w = theme.s(if kind == 0 { 400.0 } else { WIDTH_DIP }) - pad * 2;
                    let mut c = Canvas::new();
                    c.resize(w, theme.s(1000.0));
                    c.clear();
                    let mut icons = crate::procicon::IconCache::default();
                    let (mut locks, mut frozen) = (Vec::new(), None);
                    let expanded = std::collections::HashSet::new();
                    let flipped = Default::default();
                    let mut ui = Ui::new(&mut c, &theme, w, &mut icons, &mut locks, &mut frozen, &expanded, &flipped, &[]);
                    ui.kind = if kind == 0 { crate::widgets::Kind::Battery } else { crate::widgets::Kind::Cpu };
                    if kind == 0 {
                        battery_view::draw(&mut ui, &m.data);
                    } else {
                        draw_cpu(&mut ui, &m.data);
                    }
                    let used = ui.y.min(theme.s(560.0));
                    let mut card = Canvas::new();
                    card.resize(w + pad * 2, used + pad * 2);
                    card.clear();
                    // the system material as in the screenshot, then the style's tint
                    let acrylic = if light { Color::rgb(0xE4, 0xE0, 0xDE) } else { Color::rgb(0x58, 0x56, 0x56) };
                    card.fill_rect(0, 0, w + pad * 2, used + pad * 2, acrylic);
                    if let Some((tint, a)) = style.popup_fill(light) {
                        card.fill_rect(0, 0, w + pad * 2, used + pad * 2, tint.alpha(a));
                    }
                    card.blit_rect(&c, 0, 0, w, used, pad, pad);
                    sheet.push(card);
                }
            }
        }
        // side by side: battery and CPU per style
        let gap = 16;
        let width: i32 = sheet.iter().map(|c| c.w + gap).sum();
        let height = sheet.iter().map(|c| c.h).max().unwrap();
        let mut all = Canvas::new();
        all.resize(width, height);
        all.clear();
        let mut x = 0;
        for c in &sheet {
            all.blit_rect(c, 0, 0, c.w, c.h, x, 0);
            x += c.w + gap;
        }
        all.save_bmp(&out.join("style_sheet.bmp"), Color::rgb(0x6B, 0x14, 0x10)).unwrap();
        crate::i18n::set_language("en");
    }

    /// `cargo test npu_preview -- --ignored`: the NPU popup and widgets with a made-up load, to
    /// target/previews/npu.bmp.
    #[test]
    #[ignore]
    fn npu_preview() {
        use super::super::{draw_npu, Ui};
        use crate::canvas::{Canvas, Color};
        use crate::metrics::npu::{AccelKind, Accelerator};
        use crate::metrics::processes::ProcInfo;
        use crate::widgets::{ColorMode, Theme};
        let out = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target").join("previews");
        std::fs::create_dir_all(&out).unwrap();
        crate::i18n::set_language("zh");
        let mut d = crate::metrics::MetricsData::default();
        d.npu_available = true;
        d.top_n = 8;
        d.npus = vec![Accelerator { name: "Intel(R) AI Boost".into(), kind: AccelKind::Npu, vendor_id: 0x8086, device_id: 0xAD1D, luid: 1, driver: "32.0.100.5600".into(), dedicated: 0, shared: 50_641_629_184, load: Some(0.99), dedicated_used: Some(0), shared_used: Some(1_181_116_006) }];
        for i in 0..120 {
            let v = if i < 95 { 0.0 } else { 0.97 + (i % 3) as f32 * 0.01 };
            crate::metrics::push(&mut d.npu_history, v);
            crate::metrics::push(&mut d.npu_mem_history, if i < 95 { 0.0 } else { 0.023 });
        }
        d.npu = Some(0.99);
        d.top_npu = vec![ProcInfo { pid: 0, create_time: 0, name: "python.exe".into(), cpu: 0.0, mem: 0, io: 0.0, net_rx: 0.0, net_tx: 0.0, gpu: 0.99, vram: 1_181_000_000, system: false }];
        let mut sheet: Vec<Canvas> = Vec::new();
        for light in [false, true] {
            let (text, dim) = if light { (Color::rgb(0x1B, 0x1B, 0x1B), Color::rgba(0x1B, 0x1B, 0x1B, 165)) } else { (Color::rgb(255, 255, 255), Color::rgba(255, 255, 255, 197)) };
            let theme = Theme {
                text, dim, accent: crate::widgets::named_color("blue").unwrap(), outline: None, light, scale: 1.25, inner_h: 30, labels: true, font_scale: 1.3, split_pe: true, chart_w: 48.0, bar_w: 3.0,
                modes: [ColorMode::Accent; crate::widgets::MODULE_COUNT], net_rx: true, net_tx: true, net_bits: false, net_upload_first: true, temp_f: false, animate: false, battery_hours: 6, style: crate::style::Style::Windows, battery_view: Default::default(),
            };
            let pad = theme.s(PAD_DIP);
            let w = theme.s(WIDTH_DIP) - pad * 2;
            let mut c = Canvas::new();
            c.resize(w, theme.s(700.0));
            c.clear();
            let mut icons = crate::procicon::IconCache::default();
            let (mut locks, mut frozen) = (Vec::new(), None);
            let mut expanded = std::collections::HashSet::new();
            expanded.insert("more:npu".to_string());
            let flipped = Default::default();
            let mut ui = Ui::new(&mut c, &theme, w, &mut icons, &mut locks, &mut frozen, &expanded, &flipped, &[]);
            ui.kind = crate::widgets::Kind::Npu;
            draw_npu(&mut ui, &d);
            let used = ui.y;
            // the strip's NPU widgets under the popup
            let strip_h = theme.s(48.0);
            let mut card = Canvas::new();
            card.resize(w + pad * 2, used + strip_h + pad * 3);
            card.clear();
            let bg = if light { Color::rgb(0xEE, 0xEE, 0xEE) } else { Color::rgb(0x1C, 0x1C, 0x1C) };
            card.fill_rect(0, 0, w + pad * 2, used + strip_h + pad * 3, bg);
            card.blit_rect(&c, 0, 0, w, used, pad, pad);
            let mut x = pad;
            let y = used + pad * 2 + (strip_h - theme.inner_h) / 2;
            for wd in crate::widgets::build(&["npu".into(), "npu_line".into()]) {
                wd.draw(&mut card, x, y, &theme, &d);
                x += wd.width(&mut card, &theme, &d) + theme.s(8.0);
            }
            sheet.push(card);
        }
        let gap = 16;
        let width: i32 = sheet.iter().map(|c| c.w + gap).sum();
        let height = sheet.iter().map(|c| c.h).max().unwrap();
        let mut all = Canvas::new();
        all.resize(width, height);
        all.clear();
        let mut x = 0;
        for c in &sheet {
            all.blit_rect(c, 0, 0, c.w, c.h, x, 0);
            x += c.w + gap;
        }
        all.save_bmp(&out.join("npu.bmp"), Color::rgb(0x80, 0x80, 0x80)).unwrap();
        crate::i18n::set_language("en");
    }

    /// `cargo test gpu_preview -- --ignored`: the GPU popup with a made-up load, its fold closed
    /// and open, to target/previews/gpu.bmp.
    #[test]
    #[ignore]
    fn gpu_preview() {
        use super::super::{draw_gpu, Ui};
        use crate::canvas::{Canvas, Color};
        use crate::metrics::gpu::{AdapterInfo, Engine};
        use crate::widgets::{ColorMode, Theme};
        let out = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target").join("previews");
        std::fs::create_dir_all(&out).unwrap();
        crate::i18n::set_language("zh");
        let mut d = crate::metrics::MetricsData::default();
        d.gpu_available = true;
        d.top_n = 5;
        let card = AdapterInfo { name: "NVIDIA GeForce RTX 4070".into(), vendor_id: 0x10DE, device_id: 0x2786, dedicated: 12 << 30, driver: "32.0.15.6094".into(), luid: 1, enabled: true, load: Some(0.62), perf: Default::default(), dedicated_used: Some(5 << 30), shared_used: Some(300 << 20), d_state: Some(0) };
        d.gpu_primary = Some(card.clone());
        d.gpu_adapters = vec![card];
        for i in 0..120 {
            crate::metrics::push(&mut d.gpu_history, 0.55 + (i % 7) as f32 * 0.01);
            crate::metrics::push(&mut d.vram_history, 0.42);
        }
        d.gpu = Some(0.62);
        d.gpu_engines = vec![(Engine::Graphics, 0.62), (Engine::Compute, 0.08), (Engine::Copy, 0.03), (Engine::Decode, 0.21), (Engine::Encode, 0.34), (Engine::Other, 0.0)];
        d.gpu_perf = crate::metrics::gpuperf::Perf { temp: Some(61.0), core_mhz: Some(2475), mem_mhz: Some(10501), power_w: Some(142.0), power_limit_w: Some(200.0), fan_pct: Some(38), fans: crate::metrics::gpuperf::Fans::new([1480, 1510]), mem_temp: Some(72.0), ..Default::default() };
        let mut sheet: Vec<Canvas> = Vec::new();
        for light in [false, true] {
            let (text, dim) = if light { (Color::rgb(0x1B, 0x1B, 0x1B), Color::rgba(0x1B, 0x1B, 0x1B, 165)) } else { (Color::rgb(255, 255, 255), Color::rgba(255, 255, 255, 197)) };
            let theme = Theme {
                text, dim, accent: crate::widgets::named_color("blue").unwrap(), outline: None, light, scale: 1.25, inner_h: 30, labels: true, font_scale: 1.3, split_pe: true, chart_w: 48.0, bar_w: 3.0,
                modes: [ColorMode::Accent; crate::widgets::MODULE_COUNT], net_rx: true, net_tx: true, net_bits: false, net_upload_first: true, temp_f: false, animate: false, battery_hours: 6, style: crate::style::Style::Windows, battery_view: Default::default(),
            };
            let pad = theme.s(PAD_DIP);
            let w = theme.s(WIDTH_DIP) - pad * 2;
            let mut c = Canvas::new();
            c.resize(w, theme.s(900.0));
            c.clear();
            let mut icons = crate::procicon::IconCache::default();
            let (mut locks, mut frozen) = (Vec::new(), None);
            let mut expanded = std::collections::HashSet::new();
            if light {
                expanded.insert("more:gpu".to_string());
            }
            let flipped = Default::default();
            let mut ui = Ui::new(&mut c, &theme, w, &mut icons, &mut locks, &mut frozen, &expanded, &flipped, &[]);
            ui.kind = crate::widgets::Kind::Gpu;
            draw_gpu(&mut ui, &d);
            let shown = |key: &str| ui.frows.iter().any(|row| row.key == key);
            for key in ["gpu.engine_3d", "gpu.engine_compute", "gpu.engine_copy", "gpu.engine_decode", "gpu.engine_encode", "gpu.mem_temp"] {
                assert!(shown(key), "{key}");
            }
            assert_eq!(shown("gpu.engine_other"), light);
            assert_eq!(shown("gpu.fan"), light);
            let used = ui.y;
            let mut card = Canvas::new();
            card.resize(w + pad * 2, used + pad * 2);
            card.clear();
            let bg = if light { Color::rgb(0xEE, 0xEE, 0xEE) } else { Color::rgb(0x1C, 0x1C, 0x1C) };
            card.fill_rect(0, 0, w + pad * 2, used + pad * 2, bg);
            card.blit_rect(&c, 0, 0, w, used, pad, pad);
            sheet.push(card);
        }
        let gap = 16;
        let width: i32 = sheet.iter().map(|c| c.w + gap).sum();
        let height = sheet.iter().map(|c| c.h).max().unwrap();
        let mut all = Canvas::new();
        all.resize(width, height);
        all.clear();
        let mut x = 0;
        for c in &sheet {
            all.blit_rect(c, 0, 0, c.w, c.h, x, 0);
            x += c.w + gap;
        }
        all.save_bmp(&out.join("gpu.bmp"), Color::rgb(0x80, 0x80, 0x80)).unwrap();
        crate::i18n::set_language("en");
    }
}
