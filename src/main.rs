#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod canvas;
mod config;
mod diag;
mod i18n;
mod launch;
mod menu;
#[cfg(test)]
mod menu_native_test;
mod metrics;
mod about;
mod backdrop;
mod popup;
mod procicon;
mod startup;
mod style;
mod taskbar;
mod util;
mod widgets;

use canvas::{BLACK, Canvas, Color, WHITE};
use config::Config;
use metrics::Metrics;
use std::cell::RefCell;
use about::About;
use popup::Popup;
use taskbar::Taskbar;
use util::{pcwstr, wide};
use windows::Win32::UI::Controls::{
    TOOLTIPS_CLASSW, TTF_SUBCLASS, TTM_ADDTOOLW, TTM_NEWTOOLRECTW, TTM_UPDATETIPTEXTW, TTS_ALWAYSTIP, TTS_NOPREFIX, TTTOOLINFOW,
};
use i18n::t;
use widgets::{ColorMode, Kind, Theme, Widget};
use windows::Win32::Foundation::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT};
/// lives in the UI.Controls feature of the windows crate, which is not enabled
const WM_MOUSELEAVE: u32 = 0x02A3;
use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint, GetMonitorInfoW, MonitorFromWindow, ScreenToClient, MONITORINFO, MONITOR_DEFAULTTONEAREST, PAINTSTRUCT};
use windows::Win32::UI::Shell::{SHQueryUserNotificationState, QUNS_PRESENTATION_MODE, QUNS_RUNNING_D3D_FULL_SCREEN};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{w, PCWSTR};

const TIMER_ID: usize = 1;
/// floating mode: re-assert the strip above the taskbar (Explorer raises the taskbar over other
/// topmost windows whenever it is activated, e.g. when the Start menu opens)
const TIMER_ZORDER: usize = 2;
/// floating mode: short burst of z-order checks (every 16 ms) right after a shell event, because
/// Explorer raises the taskbar a few milliseconds *after* the events it emits
const TIMER_ZBURST: usize = 3;
const ZBURST_TICKS: u32 = 14;
/// Network process accounting is independent of taskbar chart refreshes.
const TIMER_NET_PROCESSES: usize = 4;
const MENU_EXIT: usize = 1;
const MENU_CONFIG: usize = 2;
const MENU_RELOAD: usize = 3;
const MENU_TASKMGR: usize = 4;
const MENU_ABOUT: usize = 5;
const MENU_AUTOSTART_ADMIN: usize = 6;

struct App {
    cfg: Config,
    hidden: HWND,
    bar: HWND,
    taskbar: Option<Taskbar>,
    metrics: Metrics,
    canvas: Canvas,
    widgets: Vec<Box<dyn Widget>>,
    /// (widget index, kind, x0, x1) of each visible widget in bar client coords, for hit-testing
    /// placed widgets: (index, kind, main-axis start, main-axis end, cross-axis start,
    /// cross-axis end) in bar coords; the main axis runs along the strip (y on a vertical taskbar)
    layout: Vec<(usize, Kind, i32, i32, i32, i32)>,
    /// mouse-drag reordering state
    drag: Option<Drag>,
    /// floating mode: the strip is a top-level window over the taskbar instead of a child
    floating: bool,
    /// floating mode: remaining burst checks
    zburst: u32,
    /// Fall back to the main tick if Windows cannot allocate the network timer.
    net_timer_failed: bool,
    popup: Popup,
    about: About,
    /// the battery charts in their own window
    charts: popup::chart_window::ChartWindow,
    /// Tooltip window naming the widget under the mouse.
    tips: HWND,
    /// the strip window and the (rect, text) per widget the tooltip's tools were made for
    tip_bar: HWND,
    tip_items: Vec<(RECT, String)>,
    sleep: metrics::sleepdrain::SleepTracker,
    keep_awake: bool,
    menu_displays: Vec<taskbar::DisplayTaskbar>,
    startup: startup::State,
    /// last logged layout (widget kinds and widths), to log only changes
    layout_sig: String,
    /// floating mode: the strip is hidden while a full-screen game or presentation runs
    fullscreen_hidden: bool,
    wm_taskbar_created: u32,
    ticks: u64,
}

/// A full-screen Direct3D game or a presentation is in front: the shell says so, or the
/// foreground window (not ours, not the desktop) covers its whole monitor, taskbar included.
fn fullscreen_active(own: HWND) -> bool {
    unsafe {
        if let Ok(s) = SHQueryUserNotificationState() {
            if s == QUNS_RUNNING_D3D_FULL_SCREEN || s == QUNS_PRESENTATION_MODE {
                return true;
            }
        }
        let fg = GetForegroundWindow();
        if fg.0.is_null() || fg == own {
            return false;
        }
        let mut cls = [0u16; 64];
        let n = GetClassNameW(fg, &mut cls) as usize;
        let cls = String::from_utf16_lossy(&cls[..n]);
        if matches!(cls.as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd" | "WinStatsPopup" | "WinStatsAbout") {
            return false;
        }
        let mut rc = RECT::default();
        if GetWindowRect(fg, &mut rc).is_err() {
            return false;
        }
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let hm = MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST);
        if !GetMonitorInfoW(hm, &mut mi).as_bool() {
            return false;
        }
        let m = mi.rcMonitor;
        rc.left <= m.left && rc.top <= m.top && rc.right >= m.right && rc.bottom >= m.bottom
    }
}

/// A widget being dragged along the strip.
struct Drag {
    /// index into `widgets` / `cfg.widgets`
    widget: usize,
    /// where the button went down and where the pointer is, bar-client coords
    start_x: i32,
    start_y: i32,
    cur_x: i32,
    cur_y: i32,
    /// true once the pointer moved far enough to count as a drag rather than a click
    active: bool,
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

fn with_app<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    APP.with(|a| a.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(f)))
}

fn configured_metrics(cfg: &Config) -> Metrics {
    let mut metrics = Metrics::new(cfg.top_processes as usize, &cfg.net_disabled, &cfg.disks_disabled);
    metrics.set_gpu_disabled(&cfg.gpu_disabled);
    metrics.proc_interval_ms = cfg.proc_update_ms;
    metrics.set_proc_filter(cfg.proc_show_system, cfg.proc_show_user);
    metrics.set_gpu_by_vram(cfg.gpu_procs_by_vram);
    metrics.set_group_pe(cfg.group_pe_cores);
    metrics
}

fn main() {
    // `--diag [file]`: dump what every metric source returns and exit (no window, no config)
    let args: Vec<String> = std::env::args().collect();
    if startup::handle_helper(&args) {
        return;
    }
    if let Some(i) = args.iter().position(|a| a == "--diag") {
        diag::run(args.get(i + 1).map(String::as_str).unwrap_or("winstats-diag.txt"));
        return;
    }
    let first_run = !Config::path().exists();
    let mut cfg = Config::load();
    i18n::set_language(&cfg.language);
    let floating = cfg.mode == "floating";
    unsafe {
        // per-monitor DPI where Windows offers it (10 1607+), system DPI awareness otherwise
        if floating || !util::set_per_monitor_dpi() {
            let _ = SetProcessDPIAware();
        }
        // single instance
        let _mutex = CreateMutexW(None, false, w!("Local\\winstats-single-instance"));
        if GetLastError() == ERROR_ALREADY_EXISTS {
            log!("already running");
            return;
        }
    }

    let hinstance: HINSTANCE = unsafe { GetModuleHandleW(None).expect("module handle").into() };

    unsafe {
        register_class(hinstance, "WinStatsHidden", Some(hidden_wndproc));
        register_class(hinstance, "WinStatsBar", Some(bar_wndproc));
        register_class(hinstance, "WinStatsPopup", Some(popup_wndproc));
        register_class(hinstance, "WinStatsShadow", Some(shadow_wndproc));
        register_class(hinstance, "WinStatsAbout", Some(about_wndproc));
        register_class(hinstance, popup::chart_window::CLASS, Some(chart_wndproc));
    }

    let hidden = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW,
            w!("WinStatsHidden"),
            w!("winstats"),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinstance),
            None,
        )
        .expect("hidden window")
    };
    metrics::net::watch(hidden);

    let wm_taskbar_created = unsafe {
        let m = RegisterWindowMessageW(w!("TaskbarCreated"));
        // let the broadcast through even if we run elevated
        let _ = ChangeWindowMessageFilterEx(hidden, m, MSGFLT_ALLOW, None);
        m
    };

    let metrics = configured_metrics(&cfg);
    if first_run {
        // do not start with widgets this machine cannot feed
        if !metrics.gpu_available {
            cfg.widgets.retain(|w| widgets::CATALOG.iter().all(|(k, n, _)| *k != Kind::Gpu || *n != w));
        }
        if !metrics.battery_available {
            cfg.widgets.retain(|w| widgets::CATALOG.iter().all(|(k, n, _)| *k != Kind::Battery || *n != w));
        }
        if !metrics.npu_available {
            cfg.widgets.retain(|w| widgets::CATALOG.iter().all(|(k, n, _)| *k != Kind::Npu || *n != w));
        }
    } else if metrics.npu_available && !cfg.npu_shown {
        // a configuration from before the NPU module: its widget once, after the GPU's
        if !cfg.widgets.iter().any(|w| matches!(w.as_str(), "npu" | "npu_line")) {
            match cfg.widgets.iter().rposition(|w| matches!(w.as_str(), "gpu" | "gpu_line")) {
                Some(p) => cfg.widgets.insert(p + 1, "npu".into()),
                None => widgets::toggle_widget(&mut cfg.widgets, "npu"),
            }
        }
    }
    if first_run || (metrics.npu_available && !cfg.npu_shown) {
        cfg.npu_shown |= metrics.npu_available;
        cfg.save();
    }
    let widgets = widgets::build(&cfg.widgets);
    let mut popup = Popup::new(hinstance, "WinStatsPopup", backdrop::Opacity::from_config(&cfg.popup_opacity)).expect("popup window");
    popup.apply_settings(&cfg);
    let about = About::new(hinstance, "WinStatsAbout").expect("about window");
    APP.with(|a| {
        *a.borrow_mut() = Some(App {
            cfg: cfg.clone(),
            hidden,
            bar: HWND::default(),
            taskbar: None,
            metrics,
            canvas: Canvas::new(),
            widgets,
            layout: Vec::new(),
            drag: None,
            floating,
            zburst: 0,
            net_timer_failed: false,
            popup,
            about,
            charts: popup::chart_window::ChartWindow::new(hinstance),
            tips: HWND::default(),
            tip_bar: HWND::default(),
            tip_items: Vec::new(),
            sleep: metrics::sleepdrain::SleepTracker::load(),
            keep_awake: false,
            menu_displays: Vec::new(),
            startup: startup::State::default(),
            layout_sig: String::new(),
            fullscreen_hidden: false,
            wm_taskbar_created,
            ticks: 0,
        })
    });

    log!("winstats started (build {}, win11={}, floating={})", util::windows_build(), util::is_windows11(), floating);
    with_app(App::sync_network_popup);
    with_app(App::tick);
    unsafe {
        SetTimer(Some(hidden), TIMER_ID, cfg.update_ms.max(250), None);
        if floating {
            SetTimer(Some(hidden), TIMER_ZORDER, 150, None);
            // react immediately when the taskbar is raised (foreground change or any top-level
            // z-order change); the timer above is only a fallback
            use windows::Win32::UI::Accessibility::SetWinEventHook;
            // system events 1..=9 cover foreground, menu popups and mouse capture; the object
            // events cover show / reorder / focus / location changes
            let _ = SetWinEventHook(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_CAPTUREEND, None, Some(shell_event_proc), 0, 0, WINEVENT_OUTOFCONTEXT);
            let _ = SetWinEventHook(EVENT_OBJECT_SHOW, EVENT_OBJECT_LOCATIONCHANGE, None, Some(shell_event_proc), 0, 0, WINEVENT_OUTOFCONTEXT);
        }
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).into() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    APP.with(|a| {
        if let Some(app) = a.borrow_mut().take() {
            app.shutdown();
        }
    });
}

unsafe fn register_class(hinstance: HINSTANCE, name: &str, proc: WNDPROC) {
    let cls = wide(name);
    let wc = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        style: CS_DBLCLKS,
        lpfnWndProc: proc,
        hInstance: hinstance,
        lpszClassName: pcwstr(&cls),
        hCursor: unsafe { LoadCursorW(None, IDC_ARROW).unwrap_or_default() },
        ..Default::default()
    };
    // keep the class name alive for the process lifetime
    std::mem::forget(cls);
    unsafe { RegisterClassExW(&wc) };
}

impl App {
    fn detach_bar(&mut self) {
        self.hide_popup("taskbar changed");
        if self.drag.take().is_some() {
            unsafe { let _ = ReleaseCapture(); }
        }
        if let Some(old) = self.taskbar.take().filter(Taskbar::alive) {
            old.restore();
        }
        unsafe {
            if IsWindow(Some(self.bar)).as_bool() {
                let _ = DestroyWindow(self.bar);
            }
        }
        self.bar = HWND::default();
        self.fullscreen_hidden = false;
    }

    fn ensure_bar(&mut self) -> bool {
        let target = taskbar::target(&self.cfg.monitor);
        if self.taskbar.as_ref().filter(|t| t.alive()).map(|t| t.tray) != target {
            self.detach_bar();
            self.taskbar = target.map(|tray| taskbar::find(self.floating, tray));
            match &self.taskbar {
                Some(t) => log!(
                    "taskbar found: tray={:?} notify={:?} rebar={:?} client={:?} dpi={}",
                    t.tray,
                    t.notify,
                    t.rebar,
                    t.client(),
                    t.dpi()
                ),
                None => {
                    return false;
                }
            }
        }
        if self.taskbar.is_none() {
            return false;
        }
        let alive = unsafe { IsWindow(Some(self.bar)).as_bool() };
        // floating: the strip is a top-level window over the taskbar, there is no parent to check
        let parent_ok = alive && (self.floating || unsafe { GetParent(self.bar).ok() } == self.taskbar.as_ref().map(|t| t.tray));
        if !alive || !parent_ok {
            if alive {
                unsafe {
                    let _ = DestroyWindow(self.bar);
                }
            }
            self.canvas = Canvas::new();
            let hinstance: HINSTANCE = unsafe { GetModuleHandleW(None).unwrap().into() };
            let bar = unsafe {
                CreateWindowExW(
                    WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                    w!("WinStatsBar"),
                    w!("winstats bar"),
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
            };
            let Ok(bar) = bar else {
                log!("CreateWindowExW(bar) failed: {:?}", bar.err());
                return false;
            };
            self.bar = bar;
            let tb = self.taskbar.as_ref().unwrap();
            if !tb.attach(bar) {
                unsafe { let _ = DestroyWindow(bar); }
                self.bar = HWND::default();
                return false;
            }
            log!("bar window {:?} attached to taskbar", bar);
        }
        true
    }

    fn is_light(&self) -> bool {
        match self.cfg.theme.as_str() {
            "light" => true,
            "dark" => false,
            _ => util::system_light_theme(),
        }
    }

    /// Resolve the theme once per draw so every element uses the same colours.
    fn theme(&self) -> Theme {
        let light = self.is_light();
        let tb = self.taskbar.as_ref().unwrap();
        let scale = tb.dpi() as f32 / 96.0;
        // widget row: the taskbar's thickness; a vertical taskbar is wide (it shows labels), so
        // there the row is 48 DIP like an ordinary taskbar
        let h = if tb.vertical() { tb.thickness().min((48.0 * scale).round() as i32) } else { tb.thickness() };
        let style = style::Style::from_config(&self.cfg.style);
        let (text, dim) = if light {
            (Color::rgb(0x1B, 0x1B, 0x1B), Color::rgba(0x1B, 0x1B, 0x1B, style.dim_alpha(true)))
        } else {
            (WHITE, Color::rgba(255, 255, 255, style.dim_alpha(false)))
        };
        let _ = BLACK;
        let mut modes = [ColorMode::Accent; widgets::MODULE_COUNT];
        for (i, k) in widgets::MODULES.iter().enumerate() {
            // colours set per module win; then the style's own; then the accent
            modes[i] = match self.cfg.colors.get(module_key(*k)) {
                Some(v) => ColorMode::parse(v),
                None if self.cfg.utilization_colors && *k == Kind::Cpu => ColorMode::Utilization,
                None if style.mono() => ColorMode::Mono,
                None => match style.module_colors(light) {
                    Some(c) => c.get(i).copied().map_or(ColorMode::Accent, ColorMode::Fixed),
                    None => ColorMode::Accent,
                },
            };
        }
        Theme {
            text,
            dim,
            // a colour too close to the background (white on light, black on dark) is shifted
            accent: match style.system_accent().then(|| util::system_accent_for(light)).flatten() {
                // the shade Windows uses on this background: already readable
                Some(c) => c,
                None => widgets::readable(if style.system_accent() { widgets::named_color("system").unwrap_or(widgets::BLUE) } else { self.cfg.accent_color() }, light),
            },
            outline: widgets::named_color(if light { &self.cfg.outline_light } else { &self.cfg.outline_dark }),
            light,
            scale,
            inner_h: ((h as f32) * 0.55).round() as i32,
            labels: self.cfg.labels,
            font_scale: if self.cfg.font_scale > 0.5 { self.cfg.font_scale } else { 1.0 },
            split_pe: self.cfg.split_pe_cores,
            chart_w: self.cfg.chart_width.clamp(20, 200) as f32,
            bar_w: widgets::bar_width_dip(&self.cfg.bar_width),
            net_rx: self.cfg.net_chart_rx,
            net_tx: self.cfg.net_chart_tx,
            net_bits: self.cfg.net_unit == "bits",
            net_upload_first: self.cfg.net_upload_first,
            temp_f: self.cfg.temp_unit == "fahrenheit",
            animate: match self.cfg.animation_mode.as_str() {
                "on" => true,
                "off" => false,
                _ => self.cfg.animations && util::animations_enabled(),
            },
            style,
            battery_view: widgets::BatteryView::parse(&self.cfg.battery_view),
            battery_hours: match self.cfg.battery_history_hours {
                // 0 = since unplugged; 72 / 168 = 3 / 7 days (the large view)
                h @ (0 | 1 | 6 | 24 | 72 | 168) => h,
                _ => 6,
            },
            modes,
        }
    }

    fn show_charts(&mut self) {
        let theme = self.theme();
        self.charts.show(&theme, theme.light, &self.metrics);
    }

    /// New data for the chart window: drawn on its next paint.
    fn render_charts(&mut self) {
        self.charts.refresh();
    }

    /// WM_PAINT of the chart window: redraw if out of date, then show it.
    fn paint_charts(&mut self) {
        if self.charts.dirty() {
            let theme = self.theme();
            self.charts.render(&theme, theme.light, &self.metrics);
        }
        self.charts.paint();
    }

    fn hide_popup(&mut self, reason: &str) {
        self.popup.hide(reason);
        self.sync_network_popup();
    }

    fn sync_network_popup(&mut self) {
        let visible = self.popup.visible && self.popup.kind == Some(Kind::Net);
        let background = self.cfg.net_background && self.widgets.iter().any(|w| w.kind() == Kind::Net);
        self.metrics.network_popup(visible, background);
        self.schedule_network_sample();
    }

    fn schedule_network_sample(&mut self) {
        // The popup HWND can be recreated when its backdrop changes.
        self.net_timer_failed = unsafe {
            if let Some(ms) = self.metrics.network_delay_ms() {
                SetTimer(Some(self.hidden), TIMER_NET_PROCESSES, ms, None) == 0
            } else {
                let _ = KillTimer(Some(self.hidden), TIMER_NET_PROCESSES);
                false
            }
        };
    }

    fn network_sample(&mut self) {
        // A queued message may outlive a close, switch or configuration reload.
        let redraw = self.metrics.refresh_network_processes();
        self.schedule_network_sample();
        if redraw && self.popup.visible && self.popup.kind == Some(Kind::Net) {
            self.render_popup(false);
        }
    }

    fn render_popup(&mut self, first: bool) {
        let theme = self.theme();
        self.popup.rows_flipped = self.cfg.popup_rows.iter().cloned().collect();
        self.popup.row_order.clone_from(&self.cfg.popup_order);
        self.popup.render(&theme, theme.light, &self.metrics, first);
        if !self.popup.visible {
            self.sync_network_popup();
        }
    }

    fn tick(&mut self) {
        self.ticks += 1;
        if !self.ensure_bar() {
            return;
        }
        // floating strip over a full-screen Direct3D game would flicker through it: hide it
        // until the game is gone (the child strip on Windows 10/11 is covered anyway)
        if self.floating {
            let fs = fullscreen_active(self.bar);
            if fs != self.fullscreen_hidden {
                self.fullscreen_hidden = fs;
                unsafe {
                    let _ = ShowWindow(self.bar, if fs { SW_HIDE } else { SW_SHOWNA });
                }
                if fs {
                    self.hide_popup("fullscreen");
                    log!("full-screen application in front: strip hidden");
                } else {
                    log!("full-screen application gone: strip back");
                    self.raise_bar();
                }
            }
        }
        self.metrics.gpu_details = self.popup.visible && self.popup.kind == Some(Kind::Gpu);
        self.metrics.npu_details = self.popup.visible && self.popup.kind == Some(Kind::Npu);
        self.metrics.control_details = self.popup.visible && self.popup.kind == Some(Kind::Battery);
        // The power worker samples fast only while the battery or CPU popup is open.
        let power_open = self.popup.visible && matches!(self.popup.kind, Some(Kind::Battery) | Some(Kind::Cpu));
        if let Some(p) = self.metrics.power_mon.as_ref() {
            p.set_active(power_open, self.cfg.update_ms);
        }
        let started = std::time::Instant::now();
        // per-process sampling only for the popups that list processes (it is the heaviest part
        // of a tick, and it runs on the thread that also animates the battery flow)
        let lists = matches!(self.popup.kind, Some(Kind::Cpu) | Some(Kind::Mem) | Some(Kind::Gpu) | Some(Kind::Npu) | Some(Kind::Disk));
        self.metrics.update(self.popup.visible && lists);
        if self.net_timer_failed {
            self.metrics.refresh_network_processes();
            self.schedule_network_sample();
        }
        // standby tracking
        let now_unix = util::now_unix();
        if let Some(b) = self.metrics.data.battery {
            let mwh = self.metrics.data.power_tel.as_ref().filter(|t| now_unix.saturating_sub(t.at_unix) <= 10 && !t.cells.is_empty() && !t.cells.iter().any(|c| c.relative)).and_then(|t| {
                let caps: Vec<u32> = t.cells.iter().filter_map(|c| c.capacity_mwh).collect();
                (caps.len() == t.cells.len()).then(|| caps.iter().sum())
            });
            if self.sleep.update(now_unix, b.level, mwh, b.on_ac) || self.metrics.data.sleeps.len() != self.sleep.events.len() {
                self.metrics.data.sleeps = self.sleep.events.clone();
            }
        }
        self.metrics.data.keep_awake = self.keep_awake;
        if !self.fullscreen_hidden {
            self.render();
        }
        self.render_charts();
        // the whole tick runs on the UI thread: anything slow here is a visible stall
        let ms = started.elapsed().as_millis();
        if ms > 250 {
            log!("slow tick: {ms} ms");
        }
    }

    /// Layout, draw and present the strip (and the popup) from the current metrics.
    fn render(&mut self) {
        let Some(tb) = self.taskbar.as_ref() else { return };
        let theme = self.theme();
        // on a vertical taskbar the widgets are stacked top to bottom, each in a row of `h`
        let vertical = tb.vertical();
        let thick = tb.thickness();
        let h = if vertical { thick.min(theme.s(48.0)) } else { thick };
        let gap = theme.s(6.0);
        let edge = theme.s(6.0);
        // natural widths; a chart marked as stretched (vertical taskbar) grows later to fill
        // what is left of its row
        let visible: Vec<_> = self.widgets.iter().enumerate().filter_map(|(i, widget)| {
            let width = widget.width(&mut self.canvas, &theme, &self.metrics);
            (width > 0).then_some((i, width))
        }).collect();
        let stretched = |i: usize| vertical && self.cfg.widgets.get(i).is_some_and(|n| self.cfg.stretched.contains(n));
        // cells: (widget index, main-axis start, cross-axis start, width)
        let mut cells: Vec<(usize, i32, i32, i32)> = Vec::with_capacity(visible.len());
        let total;
        if vertical {
            // flow layout: a row takes the next widgets while they fit side by side, rows are
            // `h` tall; stretched charts share what is left of their row, other rows are centred
            let avail = thick - edge * 2;
            let (mut row_y, mut row_x, mut row_start) = (edge, edge, 0usize);
            let mut rows: Vec<(usize, usize)> = Vec::new();
            for (i, w) in &visible {
                let cw = (*w).min(avail);
                if row_x > edge && row_x + cw > edge + avail {
                    rows.push((row_start, cells.len()));
                    row_y += h + gap;
                    row_x = edge;
                    row_start = cells.len();
                }
                cells.push((*i, row_y, row_x, cw));
                row_x += cw + gap;
            }
            if row_x > edge {
                rows.push((row_start, cells.len()));
            }
            for (a, b) in rows {
                let used: i32 = cells[a..b].iter().map(|c| c.3).sum::<i32>() + gap * (b - a - 1) as i32;
                let n_stretch = cells[a..b].iter().filter(|c| stretched(c.0)).count() as i32;
                if n_stretch > 0 {
                    // give the spare width to the stretched charts and lay the row out again
                    let share = (avail - used) / n_stretch;
                    let mut x = edge;
                    for c in &mut cells[a..b] {
                        if stretched(c.0) {
                            c.3 += share;
                        }
                        c.2 = x;
                        x += c.3 + gap;
                    }
                } else {
                    let shift = (avail - used) / 2;
                    for c in &mut cells[a..b] {
                        c.2 += shift;
                    }
                }
            }
            total = if cells.is_empty() { edge * 2 } else { row_y + h + edge };
        } else {
            let mut x = edge;
            for (i, w) in &visible {
                cells.push((*i, x, 0, *w));
                x += w + gap;
            }
            total = if cells.is_empty() { edge * 2 } else { x - gap + edge };
        }

        let (cw, ch) = if vertical { (thick.max(1), total.max(1)) } else { (total.max(1), h.max(1)) };
        self.canvas.resize(cw, ch);
        self.canvas.clear();
        // alpha 0 pixels are transparent to hit-testing on layered windows: keep the strip clickable
        self.canvas.fill_rect(0, 0, cw, ch, Color::rgba(0, 0, 0, 1));
        let y = (h - theme.inner_h) / 2;
        self.layout.clear();
        // one line per layout change so tests and bug reports can find the widgets
        let sig: Vec<String> = visible.iter().map(|(i, w)| format!("{:?}@{w}", self.widgets[*i].kind())).collect();
        let sig = sig.join(" ");
        if sig != self.layout_sig {
            self.layout_sig = sig.clone();
            log!("layout: {sig}");
        }
        for (i, main, cross, w) in &cells {
            let (wx, wy) = if vertical { (*cross, main + y) } else { (*main, y) };
            // a stretched chart is drawn with the chart width that fills its cell
            let mut fitted;
            let th: &Theme = if stretched(*i) {
                fitted = theme.clone();
                fitted.chart_w = ((w - widgets::label_width(&theme)) as f32 / theme.scale).max(10.0);
                &fitted
            } else {
                &theme
            };
            self.widgets[*i].draw(&mut self.canvas, wx, wy, th, &self.metrics);
            let cell = if vertical {
                (main - gap / 2, main + h + gap / 2, cross - gap / 2, cross + w + gap / 2)
            } else {
                (main - gap / 2, main + w + gap / 2, 0, h)
            };
            self.layout.push((*i, self.widgets[*i].kind(), cell.0, cell.1, cell.2, cell.3));
        }
        if let Some(d) = self.drag.as_ref().filter(|d| d.active) {
            // dim the dragged widget and mark the insertion slot nearest to the pointer
            if let Some((_, _, x0, x1, q0, q1)) = self.layout.iter().find(|(i, ..)| *i == d.widget) {
                let bg = if theme.light { Color::rgba(255, 255, 255, 140) } else { Color::rgba(0, 0, 0, 140) };
                if vertical {
                    self.canvas.fill_rect(*q0 + gap / 2, *x0 + gap / 2, q1 - q0 - gap, x1 - x0 - gap, bg);
                } else {
                    self.canvas.fill_rect(*x0 + gap / 2, y, x1 - x0 - gap, theme.inner_h, bg);
                }
            }
            let slot = self.drop_slot(d.cur_x, d.cur_y);
            if vertical {
                if let Some((mx, y0, y1)) = self.slot_marker_vertical(slot, gap) {
                    self.canvas.fill_rect(mx - 1, y0, theme.s(2.0), y1 - y0, theme.accent);
                }
            } else {
                let slot_x = self.slot_x(slot, gap, edge, total);
                self.canvas.fill_rect(slot_x - 1, y - theme.s(2.0), theme.s(2.0), theme.inner_h + theme.s(4.0), theme.accent);
            }
        }

        let offset = theme.s(self.cfg.offset as f32);
        let Some(rc) = tb.place(self.bar, total, &self.cfg.position, offset) else {
            self.hide_popup("strip does not fit");
            return;
        };
        if self.ticks == 1 {
            log!("placed bar at {:?}", rc);
        }
        self.update_tips(vertical);
        if let Err(e) = self.canvas.present(self.bar) {
            if self.ticks % 30 == 1 {
                log!("UpdateLayeredWindow failed: {e}");
            }
        }
        if self.popup.visible {
            self.render_popup(false);
        }
    }

    /// Where the settings menu opens: flush against the taskbar on the side away from the
    /// screen edge, so it never covers the strip, whatever the DPI. The pointer only picks the
    /// position along the taskbar.
    fn menu_anchor(&self) -> (POINT, TRACK_POPUP_MENU_FLAGS) {
        let mut pt = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut pt);
        }
        let Some(tb) = self.taskbar.as_ref() else { return (pt, TPM_LEFTALIGN | TPM_BOTTOMALIGN) };
        let mut rc = RECT::default();
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        unsafe {
            let _ = GetWindowRect(tb.tray, &mut rc);
            let _ = GetMonitorInfoW(MonitorFromWindow(tb.tray, MONITOR_DEFAULTTONEAREST), &mut mi);
        }
        let mon = mi.rcMonitor;
        if tb.vertical() {
            if rc.left <= mon.left + 10 {
                (POINT { x: rc.right, y: pt.y }, TPM_LEFTALIGN | TPM_BOTTOMALIGN)
            } else {
                (POINT { x: rc.left, y: pt.y }, TPM_RIGHTALIGN | TPM_BOTTOMALIGN)
            }
        } else if rc.top > mon.top + 10 {
            (POINT { x: pt.x, y: rc.top }, TPM_LEFTALIGN | TPM_BOTTOMALIGN)
        } else {
            (POINT { x: pt.x, y: rc.bottom }, TPM_LEFTALIGN | TPM_TOPALIGN)
        }
    }

    /// Keep a visible tooltip open by updating its rectangle and module name in place.
    fn update_tips(&mut self, vertical: bool) {
        let items: Vec<(RECT, String)> = self
            .layout
            .iter()
            .map(|(_, kind, p0, p1, q0, q1)| {
                let rect = if vertical {
                    RECT { left: *q0, top: *p0, right: *q1, bottom: *p1 }
                } else {
                    RECT { left: *p0, top: *q0, right: *p1, bottom: *q1 }
                };
                (rect, kind.title())
            })
            .collect();
        let rebuild = self.tip_bar != self.bar || self.tip_items.len() != items.len() || !unsafe { IsWindow(Some(self.tips)).as_bool() };
        if !rebuild && self.tip_items == items {
            return;
        }
        let tool = |uid: usize, rect: RECT, text: &mut Vec<u16>, bar: HWND| TTTOOLINFOW {
            // the v2 size (without lpReserved): accepted by comctl32 5 and 6
            cbSize: (std::mem::size_of::<TTTOOLINFOW>() - std::mem::size_of::<usize>()) as u32,
            uFlags: TTF_SUBCLASS,
            hwnd: bar,
            uId: uid,
            rect,
            hinst: HINSTANCE::default(),
            lpszText: windows::core::PWSTR(text.as_mut_ptr()),
            lParam: LPARAM(0),
            lpReserved: std::ptr::null_mut(),
        };
        unsafe {
            if rebuild {
                if IsWindow(Some(self.tips)).as_bool() {
                    let _ = DestroyWindow(self.tips);
                }
                let hinstance: HINSTANCE = GetModuleHandleW(None).map(|h| h.into()).unwrap_or_default();
                // owned by the hidden top-level window: the strip itself is a child of Explorer's
                // taskbar; ALWAYSTIP because the taskbar is never the active window
                self.tips = CreateWindowExW(
                    WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                    TOOLTIPS_CLASSW,
                    PCWSTR::null(),
                    WINDOW_STYLE(WS_POPUP.0 | TTS_ALWAYSTIP | TTS_NOPREFIX),
                    CW_USEDEFAULT,
                    CW_USEDEFAULT,
                    CW_USEDEFAULT,
                    CW_USEDEFAULT,
                    Some(self.hidden),
                    None,
                    Some(hinstance),
                    None,
                )
                .unwrap_or_default();
                for (uid, (rect, text)) in items.iter().enumerate() {
                    let mut w = wide(text);
                    let ti = tool(uid, *rect, &mut w, self.bar);
                    SendMessageW(self.tips, TTM_ADDTOOLW, None, Some(LPARAM(&raw const ti as isize)));
                }
            } else {
                for (uid, ((rect, text), (old_rect, old_text))) in items.iter().zip(self.tip_items.iter()).enumerate() {
                    let mut w = wide(text);
                    let ti = tool(uid, *rect, &mut w, self.bar);
                    if rect != old_rect {
                        SendMessageW(self.tips, TTM_NEWTOOLRECTW, None, Some(LPARAM(&raw const ti as isize)));
                    }
                    if text != old_text {
                        SendMessageW(self.tips, TTM_UPDATETIPTEXTW, None, Some(LPARAM(&raw const ti as isize)));
                    }
                }
            }
        }
        self.tip_bar = self.bar;
        self.tip_items = items;
    }

    /// Bar-client (x, y) as (position along the strip, position across it).
    fn axes(&self, x: i32, y: i32) -> (i32, i32) {
        if self.taskbar.as_ref().is_some_and(Taskbar::vertical) {
            (y, x)
        } else {
            (x, y)
        }
    }

    /// The placed widget under bar-client (x, y).
    fn widget_at(&self, x: i32, y: i32) -> Option<(usize, Kind, i32, i32, i32, i32)> {
        let (m, c) = self.axes(x, y);
        self.layout.iter().find(|(_, _, a, b, c0, c1)| m >= *a && m < *b && c >= *c0 && c < *c1).cloned()
    }

    /// Left click on the strip at bar-client (x, y).
    fn click(&mut self, x: i32, y: i32) {
        let Some((wi, kind, p0, p1, q0, q1)) = self.widget_at(x, y) else { return };
        let Some(tb) = self.taskbar.as_ref() else { return };
        let mut bar_rc = RECT::default();
        let mut tray_rc = RECT::default();
        unsafe {
            let _ = GetWindowRect(self.bar, &mut bar_rc);
            let _ = GetWindowRect(tb.tray, &mut tray_rc);
        }
        let anchor = if tb.vertical() {
            RECT { left: bar_rc.left + q0, top: bar_rc.top + p0, right: bar_rc.left + q1, bottom: bar_rc.top + p1 }
        } else {
            RECT { left: bar_rc.left + p0, top: bar_rc.top, right: bar_rc.left + p1, bottom: bar_rc.bottom }
        };
        let opened = self.popup.toggle(kind, wi, anchor, tray_rc);
        self.sync_network_popup();
        if opened {
            self.metrics.gpu_details = kind == Kind::Gpu;
            self.metrics.npu_details = kind == Kind::Npu;
            self.metrics.control_details = kind == Kind::Battery;
            if kind == Kind::Battery {
                self.metrics.read_controls();
            }
            if kind != Kind::Net {
                self.metrics.begin_details();
            }
            self.render_popup(true);
        }
    }

    /// Insertion slot (0..=visible count) whose boundary is nearest to bar-client x.
    fn drop_slot(&self, x: i32, y: i32) -> usize {
        if self.taskbar.as_ref().is_some_and(Taskbar::vertical) {
            return self.drop_slot_vertical(x, y);
        }
        let mut best = 0usize;
        let mut best_d = i32::MAX;
        for (k, (_, _, x0, ..)) in self.layout.iter().enumerate() {
            let d = (x - x0).abs();
            if d < best_d {
                best_d = d;
                best = k;
            }
        }
        if let Some((_, _, _, x1, ..)) = self.layout.last() {
            if (x - x1).abs() < best_d {
                best = self.layout.len();
            }
        }
        best
    }

    /// Vertical taskbar: the row under the pointer first (nearest row centre), then the boundary
    /// in that row nearest to x, so a widget can also be moved left / right within its row.
    fn drop_slot_vertical(&self, x: i32, y: i32) -> usize {
        if self.layout.is_empty() {
            return 0;
        }
        let row_p0 = self.layout.iter().map(|c| (c.2, c.3)).min_by_key(|(p0, p1)| (y - (p0 + p1) / 2).abs()).map(|(p0, _)| p0).unwrap_or(0);
        let row: Vec<(usize, &(usize, Kind, i32, i32, i32, i32))> = self.layout.iter().enumerate().filter(|(_, c)| c.2 == row_p0).collect();
        let mut best = row[0].0;
        let mut best_d = i32::MAX;
        for (k, c) in &row {
            let d = (x - c.4).abs();
            if d < best_d {
                best_d = d;
                best = *k;
            }
        }
        if let Some((k, c)) = row.last() {
            if (x - c.5).abs() < best_d {
                best = k + 1;
            }
        }
        best
    }

    /// Vertical taskbar: the insertion marker for `slot` as (x, y0, y1) in bar coords.
    fn slot_marker_vertical(&self, slot: usize, gap: i32) -> Option<(i32, i32, i32)> {
        let (c, x) = match self.layout.get(slot) {
            Some(c) => (c, c.4),
            None => {
                let c = self.layout.last()?;
                (c, c.5)
            }
        };
        Some((x, c.2 + gap / 2, c.3 - gap / 2))
    }

    /// x of a slot boundary in bar-client coords.
    fn slot_x(&self, slot: usize, _gap: i32, _edge: i32, total: i32) -> i32 {
        match self.layout.get(slot) {
            // x0 already sits in the middle of the gap before the widget
            Some((_, _, x0, ..)) => (*x0).max(1),
            None => self.layout.last().map(|(_, _, _, x1, ..)| *x1).unwrap_or(total).min(total - 2),
        }
    }

    fn drag_start(&mut self, x: i32, y: i32) {
        let Some((i, ..)) = self.widget_at(x, y) else { return };
        self.drag = Some(Drag { widget: i, start_x: x, start_y: y, cur_x: x, cur_y: y, active: false });
        unsafe {
            SetCapture(self.bar);
        }
    }

    fn drag_move(&mut self, x: i32, y: i32) {
        let threshold = self.theme().s(6.0);
        let Some(d) = self.drag.as_mut() else { return };
        d.cur_x = x;
        d.cur_y = y;
        // either direction counts: on a vertical taskbar a widget may move within its row
        if !d.active {
            if (x - d.start_x).abs() < threshold && (y - d.start_y).abs() < threshold {
                return;
            }
            d.active = true;
            self.hide_popup("drag");
        }
        self.render();
    }

    /// Button released: finish a drag (reorder) or treat it as a click.
    fn drag_end(&mut self, x: i32, y: i32) {
        unsafe {
            let _ = ReleaseCapture();
        }
        let Some(d) = self.drag.take() else { return };
        if !d.active {
            self.click(x, y);
            return;
        }
        let slot = self.drop_slot(x, y);
        let from = d.widget;
        let to = match self.layout.get(slot) {
            Some((i, ..)) => *i,
            None => self.widgets.len(),
        };
        if to != from && to != from + 1 && from < self.cfg.widgets.len() {
            let name = self.cfg.widgets.remove(from);
            let insert_at = if to > from { to - 1 } else { to };
            self.cfg.widgets.insert(insert_at.min(self.cfg.widgets.len()), name);
            self.cfg.save();
            self.widgets = widgets::build(&self.cfg.widgets);
        }
        self.render();
    }

    /// floating mode: a shell event happened; check the z-order now and keep checking every 16 ms
    /// for a short while, since the taskbar is raised slightly after the event.
    fn shell_event(&mut self) {
        self.raise_bar();
        if self.zburst == 0 {
            unsafe {
                SetTimer(Some(self.hidden), TIMER_ZBURST, 16, None);
            }
        }
        self.zburst = ZBURST_TICKS;
    }

    /// floating mode: put the strip back on top, but only when the taskbar actually covers it
    /// (an unconditional SetWindowPos would generate reorder events and feed the hook forever).
    fn raise_bar(&mut self) {
        if !self.floating || self.drag.is_some() || self.fullscreen_hidden {
            return;
        }
        let Some(tb) = self.taskbar.as_ref() else { return };
        unsafe {
            if IsWindow(Some(self.bar)).as_bool() && tb.covers(self.bar) {
                let _ = SetWindowPos(self.bar, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
            }
        }
    }

    fn reload(&mut self) {
        self.hide_popup("reload");
        self.cfg = Config::load();
        i18n::set_language(&self.cfg.language);
        self.widgets = widgets::build(&self.cfg.widgets);
        self.metrics = configured_metrics(&self.cfg);
        self.popup.apply_settings(&self.cfg);
        self.sync_network_popup();
        unsafe {
            SetTimer(Some(self.hidden), TIMER_ID, self.cfg.update_ms.max(250), None);
        }
        self.tick();
        log!("config reloaded");
    }

    fn shutdown(self) {
        unsafe {
            let _ = DestroyWindow(self.popup.hwnd);
            let _ = DestroyWindow(self.about.hwnd);
            if !self.charts.hwnd.is_invalid() {
                let _ = DestroyWindow(self.charts.hwnd);
            }
            if IsWindow(Some(self.bar)).as_bool() {
                let _ = DestroyWindow(self.bar);
            }
        }
        if let Some(tb) = &self.taskbar {
            tb.restore();
        }
    }
}

unsafe extern "system" fn shell_event_proc(
    _hook: windows::Win32::UI::Accessibility::HWINEVENTHOOK,
    event: u32,
    _hwnd: HWND,
    id_object: i32,
    _id_child: i32,
    _thread: u32,
    _time: u32,
) {
    // object events for child objects (buttons, list items, the caret...) are noise
    if event >= EVENT_OBJECT_SHOW && id_object != OBJID_WINDOW.0 {
        return;
    }
    with_app(|app| app.shell_event());
}

unsafe extern "system" fn hidden_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if matches!(msg, WM_MEASUREITEM | WM_DRAWITEM | WM_MENUCHAR | WM_ENTERIDLE)
        && let Some(result) = unsafe { menu::message(hwnd, msg, wparam, lparam) }
    {
        return result;
    }
    match msg {
        WM_TIMER => {
            if wparam.0 == TIMER_NET_PROCESSES {
                with_app(App::network_sample);
                return LRESULT(0);
            }
            if wparam.0 == TIMER_ZORDER {
                with_app(|app| app.raise_bar());
                return LRESULT(0);
            }
            if wparam.0 == TIMER_ZBURST {
                with_app(|app| {
                    app.raise_bar();
                    app.zburst = app.zburst.saturating_sub(1);
                    if app.zburst == 0 {
                        unsafe {
                            let _ = KillTimer(Some(app.hidden), TIMER_ZBURST);
                        }
                    }
                });
                return LRESULT(0);
            }
            with_app(|app| app.tick());
            LRESULT(0)
        }
        WM_ENDSESSION if wparam.0 != 0 => {
            // Windows can terminate us as soon as this handler returns.
            with_app(|app| app.metrics.shutdown_network());
            LRESULT(0)
        }
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        metrics::net::WM_APP_NET => {
            with_app(|app| {
                app.metrics.refresh_net();
                log!("net: interfaces changed, {} listed", app.metrics.net_ifaces.len());
                if app.popup.visible {
                    app.popup.relayout();
                    app.render_popup(false);
                }
            });
            LRESULT(0)
        }
        _ => {
            let created = with_app(|app| app.wm_taskbar_created).unwrap_or(0);
            if created != 0 && msg == created {
                log!("TaskbarCreated: explorer restarted, re-attaching");
                with_app(|app| {
                    app.detach_bar();
                    app.tick();
                });
                return LRESULT(0);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
    }
}

unsafe extern "system" fn bar_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_RBUTTONUP => {
            show_menu();
            LRESULT(0)
        }
        // Do not let Explorer activate the taskbar (it would eat the click while our popup is foreground).
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_LBUTTONDOWN => {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            with_app(|app| app.drag_start(x, y));
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            if wparam.0 & 0x0001 != 0 {
                let x = (lparam.0 & 0xFFFF) as i16 as i32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                with_app(|app| app.drag_move(x, y));
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            with_app(|app| app.drag_end(x, y));
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            with_app(|app| {
                app.drag = None;
                app.render();
            });
            LRESULT(0)
        }
        // The first click already toggled the popup. Ignore the second press.
        WM_LBUTTONDBLCLK => LRESULT(0),
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

unsafe extern "system" fn about_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_SETCURSOR if (lparam.0 & 0xFFFF) as u32 == HTCLIENT => {
            let mut pt = POINT::default();
            if unsafe { GetCursorPos(&mut pt).is_ok() && ScreenToClient(hwnd, &mut pt).as_bool() }
                && with_app(|app| app.about.target(pt.x, pt.y)).flatten().is_some()
                && let Ok(hand) = unsafe { LoadCursorW(None, IDC_HAND) }
            {
                unsafe { SetCursor(Some(hand)) };
                return LRESULT(1);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_ACTIVATE => {
            if wparam.0 & 0xFFFF == 0 {
                with_app(|app| app.about.hide());
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            if wparam.0 == 0x1B {
                with_app(|app| app.about.hide());
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            // Opening the browser can synchronously deactivate the window and re-enter with_app.
            match with_app(|app| app.about.target(x, y)).flatten() {
                Some(about::Action::Open(url)) => launch::open(std::ffi::OsStr::new(url)),
                Some(about::Action::Close) => { with_app(|app| app.about.hide()); }
                None => {}
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// The battery charts window: resizable, follows the mouse on the charts, Esc closes it.
unsafe extern "system" fn chart_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let xy = |l: LPARAM| ((l.0 & 0xFFFF) as i16 as i32, ((l.0 >> 16) & 0xFFFF) as i16 as i32);
    match msg {
        WM_PAINT => {
            if with_app(|app| app.paint_charts()).is_none() {
                return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
            }
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_SIZE => {
            with_app(|app| app.render_charts());
            LRESULT(0)
        }
        WM_GETMINMAXINFO => {
            let mmi = lparam.0 as *mut MINMAXINFO;
            if !mmi.is_null() {
                unsafe {
                    (*mmi).ptMinTrackSize = POINT { x: 520, y: 480 };
                }
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            unsafe {
                let mut tme = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                let _ = TrackMouseEvent(&mut tme);
            }
            let p = xy(lparam);
            with_app(|app| {
                if app.charts.mouse_at(Some(p)) {
                    app.charts.invalidate();
                }
            });
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            with_app(|app| {
                if app.charts.mouse_at(None) {
                    app.charts.invalidate();
                }
            });
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let (x, y) = xy(lparam);
            with_app(|app| {
                if let Some(a) = app.charts.click(x, y) {
                    app.popup_action(a);
                }
            });
            LRESULT(0)
        }
        WM_SETCURSOR if (lparam.0 & 0xFFFF) as u32 == HTCLIENT => {
            unsafe {
                let _ = SetCursor(LoadCursorW(None, IDC_ARROW).ok());
            }
            LRESULT(1)
        }
        WM_KEYDOWN if wparam.0 == 0x1B => {
            with_app(|app| app.charts.hide());
            LRESULT(0)
        }
        WM_CLOSE => {
            with_app(|app| app.charts.hide());
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// The popup's shadow window: nothing to handle, it never gets input.
unsafe extern "system" fn shadow_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

unsafe extern "system" fn popup_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_CLOSE => {
            with_app(|app| app.hide_popup("close"));
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            // a row that can be dragged waits for the button to come up (a click) or the mouse
            // to move (a drag); everything else reacts at once
            let pressed = with_app(|app| {
                let action = app.popup.click(x, y);
                if app.popup.press(x, y) {
                    return true;
                }
                if let Some(action) = action {
                    app.popup_action(action);
                }
                false
            })
            .unwrap_or(false);
            if pressed {
                // This window owns the drag until button-up or WM_CAPTURECHANGED.
                unsafe { SetCapture(hwnd) };
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            let action = with_app(|app| app.popup.release(x, y)).flatten();
            if let Some(released) = action {
                // outside with_app: losing the capture sends WM_CAPTURECHANGED right away
                let _ = unsafe { ReleaseCapture() };
                with_app(|app| match released {
                    Some(action) => app.popup_action(action),
                    None => app.render_popup(false),
                });
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            with_app(|app| {
                if app.popup.cancel_press() {
                    app.render_popup(false);
                }
            });
            LRESULT(0)
        }
        WM_SETCURSOR => {
            // hand over the rows that react to a click, up-down arrows while a row is dragged
            let mut pt = POINT::default();
            unsafe {
                let _ = GetCursorPos(&mut pt);
                let _ = ScreenToClient(hwnd, &mut pt);
            }
            let cursor = with_app(|app| {
                if app.popup.dragging() {
                    Some(IDC_SIZENS)
                } else {
                    (app.popup.visible && app.popup.click_target(pt.x, pt.y)).then_some(IDC_HAND)
                }
            }).flatten();
            if let Some(id) = cursor {
                if let Ok(c) = unsafe { LoadCursorW(None, id) } {
                    unsafe { SetCursor(Some(c)) };
                }
                return LRESULT(1);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_MOUSEMOVE => {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            // ask for WM_MOUSELEAVE so hover highlights go away when the mouse leaves
            let mut tme = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
            let _ = unsafe { TrackMouseEvent(&mut tme) };
            with_app(|app| {
                if app.popup.visible && app.popup.mouse_move(x, y) {
                    app.render_popup(false);
                }
            });
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            with_app(|app| {
                if app.popup.visible && app.popup.mouse_leave() {
                    app.render_popup(false);
                }
            });
            LRESULT(0)
        }
        WM_PAINT => {
            // the DWM-backed popup keeps no layered bitmap: repaint the last frame
            if with_app(|app| app.popup.paint()).is_none() {
                let mut ps = PAINTSTRUCT::default();
                unsafe {
                    BeginPaint(hwnd, &mut ps);
                    let _ = EndPaint(hwnd, &ps);
                }
            }
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        // the DWM-backed popup has a frame only to get the backdrop: no non-client area, no resizing
        WM_NCCALCSIZE if wparam.0 != 0 => LRESULT(0),
        WM_NCHITTEST => LRESULT(HTCLIENT as isize),
        WM_MOUSEWHEEL => {
            // a popup taller than the screen scrolls: three rows per notch
            let delta = ((wparam.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
            with_app(|app| {
                if app.popup.visible && app.popup.scroll_wheel(delta) {
                    app.render_popup(false);
                }
            });
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == popup::ANIM_TIMER => {
            // power-flow frames: only the band region is redrawn
            with_app(|app| app.popup.animate());
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == popup::COPY_TIMER || wparam.0 == popup::CHART_TIMER => {
            // copy flash frames; the render ends the timer when the flash is over
            with_app(|app| {
                if app.popup.visible {
                    app.render_popup(false);
                }
            });
            LRESULT(0)
        }
        WM_ACTIVATE => {
            if wparam.0 & 0xFFFF == 0 {
                let other = HWND(lparam.0 as *mut _);
                let mut cls = [0u16; 64];
                let n = unsafe { GetClassNameW(other, &mut cls) } as usize;
                let reason = format!("deactivated by {:?} '{}'", other, String::from_utf16_lossy(&cls[..n]));
                with_app(|app| app.hide_popup(&reason));
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            if wparam.0 == 0x1B {
                with_app(|app| app.hide_popup("escape"));
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

#[cfg(not(test))]
fn open_taskmgr() {
    let Some(path) = util::system_file("taskmgr.exe") else { return };
    launch::open(path.as_os_str());
}

#[cfg(test)]
thread_local! {
    static TASKMGR_REQUESTS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
fn open_taskmgr() {
    TASKMGR_REQUESTS.set(TASKMGR_REQUESTS.get() + 1);
}

#[test]
fn task_manager_only_opens_from_the_menu() {
    TASKMGR_REQUESTS.set(0);
    unsafe {
        bar_wndproc(HWND::default(), WM_LBUTTONDBLCLK, WPARAM(0), LPARAM(0));
    }
    assert_eq!(TASKMGR_REQUESTS.get(), 0);
    menu_command(MENU_TASKMGR as u32);
    assert_eq!(TASKMGR_REQUESTS.get(), 1);
}

const MENU_WIDGET_BASE: usize = 100;
const MENU_LABELS: usize = 200;
const MENU_AUTOSTART: usize = 202;
const MENU_GROUP_PE: usize = 203;
const MENU_SPLIT_PE: usize = 204;
/// vertical taskbar only: stretch one chart widget (+ CATALOG index)
const MENU_STRETCH_BASE: usize = 560;
/// per-module move: MENU_MOVE_BASE + module_index * 2 + (0 = left, 1 = right)
const MENU_MOVE_BASE: usize = 520;
const MENU_POS_RIGHT: usize = 210;
const MENU_POS_LEFT: usize = 211;
const MENU_THEME_AUTO: usize = 220;
const MENU_THEME_DARK: usize = 221;
const MENU_THEME_LIGHT: usize = 222;
/// popup background opacity: MENU_OPACITY_BASE + index in POPUP_OPACITY
const MENU_OPACITY_BASE: usize = 225;
const POPUP_OPACITY: [(&str, &str); 4] =
    [("more", "menu.opacity_more"), ("system", "menu.opacity_system"), ("less", "menu.opacity_less"), ("solid", "menu.opacity_solid")];
const MENU_INTERVAL_BASE: usize = 230;
/// process list refresh: MENU_PROC_INTERVAL_BASE + index in INTERVALS
const MENU_PROC_INTERVAL_BASE: usize = 240;
/// per-module colour: MENU_COLOR_BASE + module_index * 20 + entry
const MENU_COLOR_BASE: usize = 300;
const MENU_COLOR_STRIDE: usize = 20;
/// global accent: MENU_ACCENT_BASE + palette index
const MENU_ACCENT_BASE: usize = 450;
/// outline colour for the current (light or dark) strip: MENU_OUTLINE_BASE = the theme's grey,
/// then one entry per palette colour
const MENU_OUTLINE_BASE: usize = 660;
/// visual style: MENU_STYLE_BASE + index in style::STYLES
const MENU_STYLE_BASE: usize = 1900;
const MENU_FONT_BASE: usize = 470;
const MENU_CHART_BASE: usize = 480;
const MENU_TOP_BASE: usize = 490;
const MENU_BAR_BASE: usize = 500;
const MENU_NET_BYTES: usize = 510;
const MENU_NET_BITS: usize = 511;
const MENU_TEMP_CELSIUS: usize = 512;
const MENU_TEMP_FAHRENHEIT: usize = 513;
const MENU_NET_UPLOAD_FIRST: usize = 514;
const MENU_ANIM_AUTO: usize = 515;
const MENU_ANIM_ON: usize = 516;
const MENU_ANIM_OFF: usize = 517;
const MENU_NET_BACKGROUND: usize = 518;
/// Language commands follow the order of i18n::LOCALES.
const MENU_LANG_BASE: usize = 600;
/// + index in `BatteryView::ALL`: the battery widget's layout
const MENU_BATTERY_VIEW_BASE: usize = 540;
const MENU_DISPLAY_BASE: usize = 1000;
const TOP_COUNTS: &[u32] = &[5, 8, 10, 15, 20];
const CHART_WIDTHS: &[(u32, &str)] = &[(34, "menu.small"), (48, "menu.medium"), (64, "menu.large"), (96, "menu.extra_large")];
const FONT_SIZES: &[(f32, &str)] = &[(0.85, "menu.small"), (1.0, "menu.normal"), (1.15, "menu.large"), (1.3, "menu.extra_large")];
/// colour submenu entries before the palette
const COLOR_MODES: &[(&str, &str)] = &[("accent", "menu.accent"), ("utilization", "menu.by_utilisation"), ("mono", "menu.monochrome")];

fn module_key(k: Kind) -> &'static str {
    match k {
        Kind::Cpu => "cpu",
        Kind::Gpu => "gpu",
        Kind::Npu => "npu",
        Kind::Mem => "mem",
        Kind::Disk => "disk",
        Kind::Net => "net",
        Kind::Battery => "battery",
    }
}

const INTERVALS: &[(u32, &str)] = &[(500, "0.5 s"), (1000, "1 s"), (2000, "2 s"), (5000, "5 s")];

fn palette_color(name: &str, fallback: Color) -> Option<Color> {
    Some(widgets::named_color(name).unwrap_or(fallback))
}

fn color_submenu(cfg: &Config, mi: usize, kind: Kind) -> menu::Items {
    let mut sub = menu::Items::default();
    let current = cfg.colors.get(module_key(kind)).map(String::as_str).unwrap_or("accent");
    let base = MENU_COLOR_BASE + mi * MENU_COLOR_STRIDE;
    for (i, (name, title)) in COLOR_MODES.iter().enumerate() {
        let color = if *name == "accent" { palette_color(&cfg.accent, widgets::BLUE) } else { None };
        sub.item(base + i, &t(title), current == *name).swatch(color);
    }
    sub.separator();
    for (i, (name, title, c)) in widgets::PALETTE.iter().enumerate() {
        sub.item(base + COLOR_MODES.len() + i, &t(title), current == *name).swatch(palette_color(name, *c));
    }
    sub
}

/// Keep the command tree independent of the native menu's drawing and tracking lifetime.
fn build_menu(st: &MenuState) -> menu::Menu {
    use menu::{Icon, Items};
    let MenuState { ref cfg, hybrid, splittable, gpu_ok, npu_ok, battery_ok, dpi, vertical, light, .. } = *st;
    let mut menu = Items::default();
    for (mi, kind) in widgets::MODULES.iter().enumerate() {
        // most machines have no NPU: no entry at all rather than a greyed one
        if *kind == Kind::Npu && !npu_ok && !widgets::CATALOG.iter().any(|(k, n, _)| *k == Kind::Npu && cfg.widgets.iter().any(|w| w == n)) {
            continue;
        }
        let mut sub = Items::default();
        for (i, (k, name, title)) in widgets::CATALOG.iter().enumerate() {
            if k != kind {
                continue;
            }
            let on = cfg.widgets.iter().any(|w| w == name);
            sub.item(MENU_WIDGET_BASE + i, &t(title), on);
            if vertical && on && widgets::is_chart(name) {
                sub.item(MENU_STRETCH_BASE + i, &t("menu.stretch_chart"), cfg.stretched.iter().any(|w| w == name));
            }
        }
        if *kind != Kind::Battery {
            sub.separator();
            sub.submenu(&t("menu.colour"), color_submenu(cfg, mi, *kind)).icon(Icon::Accent);
        } else {
            let current = widgets::BatteryView::parse(&cfg.battery_view);
            let mut vs = Items::default();
            for (i, (v, _, title)) in widgets::BatteryView::ALL.iter().enumerate() {
                vs.item(MENU_BATTERY_VIEW_BASE + i, &t(title), *v == current);
            }
            sub.submenu(&t("menu.battery_view"), vs).icon(Icon::Battery);
        }
        if *kind == Kind::Cpu && splittable {
            sub.item(MENU_SPLIT_PE, &t(if hybrid { "menu.show_pe_splitter" } else { "menu.show_splitter" }), cfg.split_pe_cores);
        }
        if *kind == Kind::Cpu && hybrid {
            sub.item(MENU_GROUP_PE, &t("menu.group_pe_cores"), cfg.group_pe_cores);
        }
        if *kind == Kind::Net {
            let mut units = Items::default();
            units.item(MENU_NET_BYTES, &t("menu.bytes_per_second"), cfg.net_unit != "bits");
            units.item(MENU_NET_BITS, &t("menu.bits_per_second"), cfg.net_unit == "bits");
            sub.submenu(&t("menu.speed_units"), units).icon(Icon::Net);
            sub.item(MENU_NET_UPLOAD_FIRST, &t("menu.upload_first"), cfg.net_upload_first);
            sub.item(MENU_NET_BACKGROUND, &t("menu.net_background"), cfg.net_background);
        }
        sub.separator();
        sub.item(MENU_MOVE_BASE + mi * 2, &t("menu.move_left"), false);
        sub.item(MENU_MOVE_BASE + mi * 2 + 1, &t("menu.move_right"), false);
        let monitoring = widgets::CATALOG.iter().any(|(k, n, _)| k == kind && cfg.widgets.iter().any(|w| w == n));
        let available = match kind {
            Kind::Gpu => gpu_ok,
            Kind::Npu => npu_ok,
            Kind::Battery => battery_ok,
            _ => true,
        };
        let title = if available { kind.title() } else { format!("{}  {}", kind.title(), t("menu.na")) };
        menu.submenu(&title, sub).icon(Icon::of(*kind)).monitoring(available && monitoring).enabled(available);
    }
    menu.separator();
    // appearance and behaviour in one submenu
    let mut settings = Items::default();
    settings.item(MENU_LABELS, &t("menu.labels"), cfg.labels).icon(Icon::Labels);

    let mut accent = Items::default();
    for (i, (name, title, c)) in widgets::PALETTE.iter().enumerate() {
        accent.item(MENU_ACCENT_BASE + i, &t(title), cfg.accent == *name).swatch(palette_color(name, *c));
    }
    settings.submenu(&t("menu.accent_colour"), accent).icon(Icon::Accent);

    // the strip's current look (light or dark taskbar) gets its own outline colour
    let mut outline = Items::default();
    let current = if light { &cfg.outline_light } else { &cfg.outline_dark };
    outline.item(MENU_OUTLINE_BASE, &t("menu.outline_default"), current.is_empty());
    for (i, (name, title, c)) in widgets::PALETTE.iter().enumerate().skip(1) {
        outline.item(MENU_OUTLINE_BASE + i, &t(title), current == name).swatch(Some(*c));
    }
    settings.submenu(&t("menu.outline_colour"), outline).icon(Icon::Outline);

    let mut font = Items::default();
    for (i, (scale, title)) in FONT_SIZES.iter().enumerate() {
        font.item(MENU_FONT_BASE + i, &t(title), (cfg.font_scale - scale).abs() < 0.01);
    }
    settings.submenu(&t("menu.font_size"), font).icon(Icon::Font);

    let mut chart = Items::default();
    for (i, (w, title)) in CHART_WIDTHS.iter().enumerate() {
        chart.item(MENU_CHART_BASE + i, &t(title), cfg.chart_width == *w);
    }
    settings.submenu(&t("menu.chart_width"), chart).icon(Icon::ChartWidth);

    let mut bars = Items::default();
    for (i, (name, _, title)) in widgets::BAR_WIDTHS.iter().enumerate() {
        bars.item(MENU_BAR_BASE + i, &t(title), cfg.bar_width == *name);
    }
    settings.submenu(&t("menu.bar_width"), bars).icon(Icon::BarWidth);

    let mut top = Items::default();
    for (i, n) in TOP_COUNTS.iter().enumerate() {
        top.item(MENU_TOP_BASE + i, &n.to_string(), cfg.top_processes == *n);
    }
    settings.submenu(&t("menu.top_processes"), top).icon(Icon::Processes);

    let mut pos = Items::default();
    pos.item(MENU_POS_RIGHT, &t("menu.pos_right"), cfg.position != "left");
    pos.item(MENU_POS_LEFT, &t("menu.pos_left"), cfg.position == "left");
    settings.submenu(&t("menu.position"), pos).icon(Icon::Position);
    let mut displays = Items::default();
    displays.item(MENU_DISPLAY_BASE, &t("menu.primary_display"), cfg.monitor.is_empty());
    for (i, display) in st.displays.iter().enumerate() {
        displays.item(MENU_DISPLAY_BASE + 1 + i, &display.label, cfg.monitor == display.id);
    }
    menu.submenu(&t("menu.display"), displays).icon(Icon::Strip);

    let mut interval = Items::default();
    for (i, (ms, title)) in INTERVALS.iter().enumerate() {
        interval.item(MENU_INTERVAL_BASE + i, title, cfg.update_ms == *ms);
    }
    settings.submenu(&t("menu.update_interval"), interval).icon(Icon::Interval);

    let mut proc_interval = Items::default();
    for (i, (ms, title)) in INTERVALS.iter().enumerate() {
        proc_interval.item(MENU_PROC_INTERVAL_BASE + i, title, cfg.proc_update_ms == *ms);
    }
    settings.submenu(&t("menu.proc_interval"), proc_interval).icon(Icon::ProcInterval);

    let mut theme = Items::default();
    theme.item(MENU_THEME_AUTO, &t("menu.theme_auto"), cfg.theme == "auto");
    theme.item(MENU_THEME_DARK, &t("menu.theme_dark"), cfg.theme == "dark");
    theme.item(MENU_THEME_LIGHT, &t("menu.theme_light"), cfg.theme == "light");
    settings.submenu(&t("menu.theme"), theme).icon(Icon::Theme);

    let mut styles = Items::default();
    for (i, (value, key)) in style::STYLES.iter().enumerate() {
        styles.item(MENU_STYLE_BASE + i, &t(key), style::Style::from_config(&cfg.style) == style::Style::from_config(value));
    }
    settings.submenu(&t("menu.style"), styles).icon(Icon::Style);

    let mut opacity = Items::default();
    for (i, (value, key)) in POPUP_OPACITY.iter().enumerate() {
        opacity.item(MENU_OPACITY_BASE + i, &t(key), cfg.popup_opacity == *value);
    }
    settings.submenu(&t("menu.popup_opacity"), opacity).icon(Icon::Opacity);
    let mut temps = Items::default();
    temps.item(MENU_TEMP_CELSIUS, &t("menu.celsius"), cfg.temp_unit != "fahrenheit");
    temps.item(MENU_TEMP_FAHRENHEIT, &t("menu.fahrenheit"), cfg.temp_unit == "fahrenheit");
    settings.submenu(&t("menu.temp_units"), temps).icon(Icon::Temperature);
    let mut anim = Items::default();
    let mode = cfg.animation_mode.as_str();
    let windows_on = util::animations_enabled();
    let auto_label = format!("{}  ({})", t("menu.anim_auto"), t(if windows_on { "menu.anim_windows_on" } else { "menu.anim_windows_off" }));
    anim.item(MENU_ANIM_AUTO, &auto_label, mode != "on" && mode != "off");
    anim.item(MENU_ANIM_ON, &t("menu.anim_on"), mode == "on");
    anim.item(MENU_ANIM_OFF, &t("menu.anim_off"), mode == "off");
    settings.submenu(&t("menu.animations"), anim).icon(Icon::Animation);

    let mut lang = Items::default();
    let selected = i18n::language_index(&cfg.language);
    for (i, (_, name, _)) in i18n::LOCALES.iter().enumerate() {
        lang.item(MENU_LANG_BASE + i, name, i == selected);
    }
    settings.submenu(&t("menu.language"), lang).icon(Icon::Language);
    menu.submenu(&t("menu.settings"), settings).icon(Icon::Gear);

    menu.separator();
    menu.item(MENU_AUTOSTART, &t("menu.start_with_windows"), st.startup.normal).icon(Icon::Power);
    menu.item(MENU_AUTOSTART_ADMIN, &t("menu.start_with_windows_admin"), st.startup.admin).icon(Icon::Shield);
    menu.separator();
    menu.item(MENU_TASKMGR, &t("menu.task_manager"), false).icon(Icon::Pulse);
    menu.item(MENU_CONFIG, &t("menu.open_config"), false).icon(Icon::File);
    menu.item(MENU_RELOAD, &t("menu.reload_config"), false).icon(Icon::Reload);
    menu.separator();
    menu.item(MENU_ABOUT, &t("menu.about"), false).icon(Icon::Info);
    menu.separator();
    menu.item(MENU_EXIT, &t("menu.exit"), false).icon(Icon::Close);
    let accent = if style::Style::from_config(&cfg.style).system_accent() {
        util::system_accent_for(light).unwrap_or(widgets::BLUE)
    } else {
        cfg.accent_color()
    };
    menu::Menu::new(menu, dpi, light, widgets::readable(accent, light))
}

/// Add `item` to the list when absent, remove it when present.
fn toggle(list: &mut Vec<String>, item: String) {
    if let Some(i) = list.iter().position(|s| *s == item) {
        list.remove(i);
    } else {
        list.push(item);
    }
}

/// Everything the menu builder needs, snapshotted from the app so no borrow is held while
/// the menu runs its modal loop.
struct MenuState {
    hidden: HWND,
    startup: startup::State,
    cfg: Config,
    hybrid: bool,
    splittable: bool,
    gpu_ok: bool,
    npu_ok: bool,
    battery_ok: bool,
    displays: Vec<taskbar::DisplayTaskbar>,
    dpi: u32,
    /// the taskbar is docked at a side: the vertical-layout items are shown
    vertical: bool,
    /// the strip is drawn for a light taskbar: the outline colour item edits `outline_light`
    light: bool,
    /// where the menu opens and which corner of it sits there (see `App::menu_anchor`)
    anchor: POINT,
    align: TRACK_POPUP_MENU_FLAGS,
}

/// Keep display IDs stable while the menu stays open.
fn menu_state(fresh: bool) -> Option<MenuState> {
    let startup = fresh.then(startup::State::read);
    with_app(|app| {
        if let Some(state) = startup { app.startup = state; }
        if fresh { app.menu_displays = taskbar::displays(); }
        let (anchor, align) = app.menu_anchor();
        MenuState {
            hidden: app.hidden,
            startup: app.startup,
            cfg: app.cfg.clone(),
            hybrid: app.metrics.cpu_hybrid(),
            splittable: app.metrics.cpu_breaks().iter().any(|b| *b),
            gpu_ok: app.metrics.gpu_available,
            npu_ok: app.metrics.npu_available,
            battery_ok: app.metrics.battery_available,
            displays: app.menu_displays.clone(),
            dpi: app.taskbar.as_ref().map(|t| t.dpi()).or_else(|| util::dpi_for_window(app.hidden)).unwrap_or(96),
            vertical: app.taskbar.as_ref().is_some_and(Taskbar::vertical),
            light: app.is_light(),
            anchor,
            align,
        }
    })
}

/// Commands that change a setting and keep the menu open; the rest close it.
fn menu_sticky(id: u32) -> bool {
    let id = id as usize;
    match id {
        MENU_EXIT | MENU_CONFIG | MENU_RELOAD | MENU_TASKMGR | MENU_ABOUT | MENU_AUTOSTART_ADMIN => false,
        MENU_AUTOSTART => with_app(|app| !app.startup.admin).unwrap_or(false),
        c if (MENU_DISPLAY_BASE..MENU_STYLE_BASE).contains(&c) => false,
        _ => true,
    }
}

fn menu_rebuild() -> Option<menu::Menu> {
    menu_state(false).map(|st| build_menu(&st))
}

#[cfg(test)]
fn test_menu_state() -> MenuState {
    MenuState {
        startup: startup::State::default(),
        hidden: HWND::default(), cfg: Config::default(), hybrid: true, splittable: true,
        gpu_ok: true, npu_ok: true, battery_ok: true, displays: Vec::new(), dpi: 96,
        vertical: true, light: false, anchor: POINT::default(), align: TPM_LEFTALIGN,
    }
}

#[cfg(test)]
#[test]
fn local_context_menu() {
    fn title_at(menu: HMENU, pos: i32) -> String {
        let mut buf = [0u16; 256];
        let n = unsafe { GetMenuStringW(menu, pos as u32, Some(&mut buf), MF_BYPOSITION) };
        String::from_utf16_lossy(&buf[..n as usize])
    }

    fn collect(menu: HMENU, titles: &mut Vec<String>) {
        unsafe {
            for i in 0..GetMenuItemCount(Some(menu)) {
                let title = title_at(menu, i);
                if !title.is_empty() {
                    titles.push(title);
                }
                let sub = GetSubMenu(menu, i);
                if !sub.is_invalid() {
                    collect(sub, titles);
                }
            }
        }
    }

    let mut st = test_menu_state();
    for (lang, selected) in [("zh", 1), ("en", 0)] {
        st.cfg.language = lang.into();
        st.startup = startup::State { normal: lang == "zh", admin: lang == "en" };
        i18n::set_language(lang);
        let native = menu::Native::new(build_menu(&st), false).unwrap();
        let menu = native.root();
        let mut titles = Vec::new();
        collect(menu, &mut titles);
        let order = unsafe { GetMenuState(menu, MENU_NET_UPLOAD_FIRST as u32, MF_BYCOMMAND) };
        let background = unsafe { GetMenuState(menu, MENU_NET_BACKGROUND as u32, MF_BYCOMMAND) };
        let taskmgr = unsafe { GetMenuState(menu, MENU_TASKMGR as u32, MF_BYCOMMAND) };
        for (cmd, checked) in [(MENU_AUTOSTART, st.startup.normal), (MENU_AUTOSTART_ADMIN, st.startup.admin)] {
            let state = unsafe { GetMenuState(menu, cmd as u32, MF_BYCOMMAND) };
            assert_ne!(state, u32::MAX);
            assert_eq!(state & MF_CHECKED.0 != 0, checked);
        }
        let logon = [t("menu.start_with_windows"), t("menu.start_with_windows_admin")];
        assert!(titles.windows(2).any(|pair| pair == logon));
        let mut root = 0..unsafe { GetMenuItemCount(Some(menu)) };
        assert!(!root.clone().any(|i| title_at(menu, i) == t("menu.language")));
        let pos = root.find(|&i| title_at(menu, i) == t("menu.settings")).unwrap();
        let settings = unsafe { GetSubMenu(menu, pos) };
        let last = unsafe { GetMenuItemCount(Some(settings)) } - 1;
        assert!(last >= 1);
        assert_eq!(title_at(settings, last - 1), t("menu.animations"));
        assert_eq!(title_at(settings, last), t("menu.language"));
        let language = unsafe { GetSubMenu(settings, last) };
        assert_eq!(unsafe { GetMenuItemCount(Some(language)) }, 2);
        for (i, label) in ["English", "简体中文"].into_iter().enumerate() {
            assert_eq!(title_at(language, i as i32), label);
            assert_eq!(unsafe { GetMenuItemID(language, i as i32) }, (MENU_LANG_BASE + i) as u32);
            let state = unsafe { GetMenuState(language, i as u32, MF_BYPOSITION) };
            assert_eq!(state & MF_CHECKED.0 != 0, i == selected);
        }
        assert_ne!(order, u32::MAX);
        assert_eq!(order & MF_CHECKED.0 != 0, st.cfg.net_upload_first);
        assert_ne!(background, u32::MAX);
        assert_eq!(background & MF_CHECKED.0 != 0, st.cfg.net_background);
        assert_eq!(taskmgr & (MF_DISABLED.0 | MF_GRAYED.0), 0);
        st.cfg.net_upload_first = !st.cfg.net_upload_first;
        st.cfg.net_background = !st.cfg.net_background;
        let network_options = [t("menu.upload_first"), t("menu.net_background")];
        assert!(titles.windows(2).any(|pair| pair == network_options));
        for key in ["menu.settings", "menu.update_interval", "menu.speed_units", "menu.task_manager", "menu.about"] {
            assert!(titles.contains(&t(key)), "{key}");
        }
        let text = titles.join("\n").to_lowercase();
        for removed in ["remote", "agent", "check for updates", "check updates", "dns", "ping", "远程", "检查更新", "共享本机"] {
            assert!(!text.contains(removed), "{removed}");
        }
    }
}

fn menu_command(cmd: u32) {
    match cmd as usize {
        0 => {}
        MENU_EXIT => unsafe { PostQuitMessage(0) },
        MENU_TASKMGR => open_taskmgr(),
        MENU_CONFIG => launch::open(Config::path().as_os_str()),
        MENU_ABOUT => {
            with_app(|app| {
                app.hide_popup("about");
                let theme = app.theme();
                app.about.show(&theme, theme.light);
            });
        }
        MENU_RELOAD => {
            with_app(|app| app.reload());
        }
        MENU_AUTOSTART | MENU_AUTOSTART_ADMIN => {
            if let Some(state) = with_app(|app| app.startup) {
                startup::toggle(state, cmd as usize == MENU_AUTOSTART_ADMIN);
                // Only an ordinary toggle keeps the menu open. When a UAC
                // request is pending, the next menu open reads the result.
                if cmd as usize == MENU_AUTOSTART && !state.admin {
                    let normal = startup::State::normal_enabled();
                    with_app(|app| app.startup.normal = normal);
                }
            }
        }
        other => {
            with_app(|app| app.apply_menu(other));
        }
    }
}

fn show_menu() {
    let Some(st) = menu_state(true) else { return };
    let menu = build_menu(&st);
    let cmd = unsafe {
        let _ = SetForegroundWindow(st.hidden);
        let r = menu::track(st.hidden, menu, st.anchor, st.align, menu::Actions {
            is_strip: |hwnd| with_app(|app| app.bar == hwnd).unwrap_or(false),
            sticky: menu_sticky,
            apply: menu_command,
            rebuild: menu_rebuild,
        });
        let _ = PostMessageW(Some(st.hidden), WM_NULL, WPARAM(0), LPARAM(0));
        r
    };
    menu_command(cmd);
}

impl App {
    /// A click on a toggling row in the popup: flip the item in the config, save, re-render.
    fn popup_action(&mut self, action: popup::Action) {
        match &action {
            popup::Action::OpenUri(uri) => {
                self.hide_popup("open settings");
                launch::settings(uri);
                return;
            }
            popup::Action::KeepAwake(on) => {
                metrics::quick::set_keep_awake(*on);
                self.keep_awake = *on;
                self.metrics.data.keep_awake = *on;
                self.render_popup(false);
                return;
            }
            popup::Action::ScreenOff(on_ac, secs) => {
                metrics::quick::set_screen_timeout(*on_ac, *secs);
                self.metrics.data.screen_off = metrics::quick::screen_timeouts();
                self.render_popup(false);
                return;
            }
            popup::Action::Track => {
                // a click on a history chart: the charts in their own window, the popup steps back
                self.hide_popup("charts");
                self.show_charts();
                return;
            }
            popup::Action::BatteryRange(hours) => {
                self.cfg.battery_history_hours = *hours;
                self.cfg.save();
                self.render_popup(false);
                self.render_charts();
                return;
            }
            popup::Action::Copy(text) => {
                if util::set_clipboard(self.popup.hwnd, text) {
                    self.popup.flash_copied(text);
                    self.render_popup(false);
                } else {
                    util::log("clipboard: copy failed");
                }
                return;
            }
            popup::Action::GpuSort(by_vram) => {
                self.cfg.gpu_procs_by_vram = *by_vram;
                self.cfg.save();
                self.metrics.set_gpu_by_vram(*by_vram);
                self.popup.gpu_by_vram = *by_vram;
                self.render_popup(false);
                return;
            }
            popup::Action::MemBar(bar) => {
                self.cfg.mem_breakdown_bar = *bar;
                self.cfg.save();
                self.popup.mem_bar = *bar;
                // the bar is lower than the pie: size the window to it again
                self.popup.relayout();
                self.render_popup(false);
                return;
            }
            popup::Action::ProcFilter(system) => {
                // one of the two stays on, or the lists would be empty
                let (mut sys, mut user) = (self.cfg.proc_show_system, self.cfg.proc_show_user);
                if *system { sys = !sys } else { user = !user }
                if !sys && !user {
                    return;
                }
                self.cfg.proc_show_system = sys;
                self.cfg.proc_show_user = user;
                self.cfg.save();
                self.metrics.set_proc_filter(sys, user);
                self.popup.proc_filter = (sys, user);
                // rebuild the lists now rather than on the next refresh
                self.metrics.refresh_processes();
                self.render_popup(false);
                return;
            }
            popup::Action::Expand(key) => {
                self.popup.toggle_expand(key.clone());
                // the block grew or shrank: size the window to it again
                self.popup.relayout();
                // the "More" folds are remembered, the other expanders last one popup
                if key.starts_with("more:") {
                    toggle(&mut self.cfg.popup_more, key.clone());
                    self.cfg.save();
                }
                self.render_popup(false);
                return;
            }
            popup::Action::ToggleRow(key) => {
                toggle(&mut self.cfg.popup_rows, key.clone());
                self.cfg.save();
                self.render_popup(false);
                return;
            }
            popup::Action::MoveRows(order) => {
                self.cfg.popup_order.clone_from(order);
                self.cfg.save();
                self.render_popup(false);
                return;
            }
            popup::Action::ToggleNetSeries(rx) => {
                // at least one series stays on
                if *rx {
                    if self.cfg.net_chart_tx {
                        self.cfg.net_chart_rx = !self.cfg.net_chart_rx;
                    }
                } else if self.cfg.net_chart_rx {
                    self.cfg.net_chart_tx = !self.cfg.net_chart_tx;
                }
                self.cfg.save();
                self.render_popup(false);
                return;
            }
            popup::Action::LockProc(row, p) => {
                self.popup.toggle_lock(*row, p.clone());
                self.render_popup(false);
                return;
            }
            popup::Action::KillProc(pid, create_time) => {
                if !metrics::processes::kill(*pid, *create_time) {
                    util::log(&format!("kill {pid}: refused"));
                }
                self.popup.unlock(*pid, *create_time);
                self.render_popup(false);
                return;
            }
            _ => {}
        }
        // at least one interface / disk must stay on, otherwise the widget shows nothing
        match action {
            popup::Action::ToggleNet(alias) => {
                let last = self.metrics.net_ifaces.iter().filter(|i| i.enabled).count() <= 1
                    && self.metrics.net_ifaces.iter().any(|i| i.enabled && i.alias == alias);
                if last {
                    return;
                }
                toggle(&mut self.cfg.net_disabled, alias);
                self.metrics.set_net_disabled(&self.cfg.net_disabled);
            }
            popup::Action::ToggleDisk(model) => {
                let last = self.metrics.disks.iter().filter(|d| d.enabled).count() <= 1
                    && self.metrics.disks.iter().any(|d| d.enabled && d.model == model);
                if last {
                    return;
                }
                toggle(&mut self.cfg.disks_disabled, model);
                self.metrics.set_disks_disabled(&self.cfg.disks_disabled);
            }
            popup::Action::SelectGpu(name) => {
                // the chosen adapter alone: the popup, the load and the widget follow it
                // Keep preferences for external adapters that are currently unplugged.
                let here = &self.metrics.gpu_adapters;
                self.cfg.gpu_disabled.retain(|n| !here.iter().any(|a| a.name == *n));
                self.cfg.gpu_disabled.extend(here.iter().filter(|a| a.name != name).map(|a| a.name.clone()));
                self.metrics.set_gpu_disabled(&self.cfg.gpu_disabled);
            }
            _ => return,
        }
        self.cfg.save();
        self.render_popup(false);
    }

    fn apply_menu(&mut self, cmd: usize) {
        let mut interval_changed = false;
        match cmd {
            MENU_LABELS => self.cfg.labels = !self.cfg.labels,
            c if (MENU_STRETCH_BASE..MENU_STRETCH_BASE + widgets::CATALOG.len()).contains(&c) => {
                toggle(&mut self.cfg.stretched, widgets::CATALOG[c - MENU_STRETCH_BASE].1.to_string());
            }
            MENU_SPLIT_PE => self.cfg.split_pe_cores = !self.cfg.split_pe_cores,
            MENU_NET_BYTES => self.cfg.net_unit = "bytes".into(),
            MENU_NET_BITS => self.cfg.net_unit = "bits".into(),
            MENU_NET_UPLOAD_FIRST => self.cfg.net_upload_first = !self.cfg.net_upload_first,
            MENU_NET_BACKGROUND => self.cfg.net_background = !self.cfg.net_background,
            c if (MENU_BATTERY_VIEW_BASE..MENU_BATTERY_VIEW_BASE + widgets::BatteryView::ALL.len()).contains(&c) => {
                self.cfg.battery_view = widgets::BatteryView::ALL[c - MENU_BATTERY_VIEW_BASE].1.into();
            }
            MENU_TEMP_CELSIUS => self.cfg.temp_unit = "celsius".into(),
            MENU_TEMP_FAHRENHEIT => self.cfg.temp_unit = "fahrenheit".into(),
            MENU_ANIM_AUTO | MENU_ANIM_ON | MENU_ANIM_OFF => {
                self.cfg.animation_mode = match cmd {
                    MENU_ANIM_ON => "on",
                    MENU_ANIM_OFF => "off",
                    _ => "auto",
                }
                .into();
                self.cfg.animations = true;
            }
            c if (MENU_MOVE_BASE..MENU_MOVE_BASE + widgets::MODULES.len() * 2).contains(&c) => {
                let mi = (c - MENU_MOVE_BASE) / 2;
                let dir = if (c - MENU_MOVE_BASE) % 2 == 0 { -1 } else { 1 };
                widgets::move_module(&mut self.cfg.widgets, widgets::MODULES[mi], dir);
            }
            MENU_GROUP_PE => {
                self.cfg.group_pe_cores = !self.cfg.group_pe_cores;
                self.metrics.set_group_pe(self.cfg.group_pe_cores);
            }
            c if (MENU_LANG_BASE..MENU_LANG_BASE + i18n::LOCALES.len()).contains(&c) => {
                i18n::LOCALES[c - MENU_LANG_BASE].0.clone_into(&mut self.cfg.language);
                i18n::set_language(&self.cfg.language);
            }
            c if (MENU_TOP_BASE..MENU_TOP_BASE + TOP_COUNTS.len()).contains(&c) => {
                self.cfg.top_processes = TOP_COUNTS[c - MENU_TOP_BASE];
                self.metrics.set_top_n(self.cfg.top_processes as usize);
            }
            c if (MENU_CHART_BASE..MENU_CHART_BASE + CHART_WIDTHS.len()).contains(&c) => {
                self.cfg.chart_width = CHART_WIDTHS[c - MENU_CHART_BASE].0;
            }
            c if (MENU_BAR_BASE..MENU_BAR_BASE + widgets::BAR_WIDTHS.len()).contains(&c) => {
                self.cfg.bar_width = widgets::BAR_WIDTHS[c - MENU_BAR_BASE].0.to_string();
            }
            c if (MENU_FONT_BASE..MENU_FONT_BASE + FONT_SIZES.len()).contains(&c) => {
                self.cfg.font_scale = FONT_SIZES[c - MENU_FONT_BASE].0;
            }
            c if (MENU_OUTLINE_BASE..MENU_OUTLINE_BASE + widgets::PALETTE.len()).contains(&c) => {
                let value = if c == MENU_OUTLINE_BASE { String::new() } else { widgets::PALETTE[c - MENU_OUTLINE_BASE].0.to_string() };
                if self.is_light() {
                    self.cfg.outline_light = value;
                } else {
                    self.cfg.outline_dark = value;
                }
            }
            c if (MENU_ACCENT_BASE..MENU_ACCENT_BASE + widgets::PALETTE.len()).contains(&c) => {
                self.cfg.accent = widgets::PALETTE[c - MENU_ACCENT_BASE].0.to_string();
            }
            c if (MENU_COLOR_BASE..MENU_COLOR_BASE + widgets::MODULES.len() * MENU_COLOR_STRIDE).contains(&c) => {
                let mi = (c - MENU_COLOR_BASE) / MENU_COLOR_STRIDE;
                let entry = (c - MENU_COLOR_BASE) % MENU_COLOR_STRIDE;
                let value = if entry < COLOR_MODES.len() {
                    COLOR_MODES[entry].0
                } else {
                    widgets::PALETTE.get(entry - COLOR_MODES.len()).map(|p| p.0).unwrap_or("accent")
                };
                let key = module_key(widgets::MODULES[mi]).to_string();
                if value == "accent" {
                    self.cfg.colors.remove(&key);
                } else {
                    self.cfg.colors.insert(key, value.to_string());
                }
                self.cfg.utilization_colors = false;
            }
            MENU_DISPLAY_BASE => self.cfg.monitor.clear(),
            c if (MENU_DISPLAY_BASE + 1..MENU_STYLE_BASE).contains(&c) => {
                let Some(display) = self.menu_displays.get(c - MENU_DISPLAY_BASE - 1) else { return };
                self.cfg.monitor = display.id.clone();
            }
            MENU_POS_RIGHT => self.cfg.position = "right".into(),
            MENU_POS_LEFT => self.cfg.position = "left".into(),
            MENU_THEME_AUTO => self.cfg.theme = "auto".into(),
            MENU_THEME_DARK => self.cfg.theme = "dark".into(),
            MENU_THEME_LIGHT => self.cfg.theme = "light".into(),
            c if (MENU_STYLE_BASE..MENU_STYLE_BASE + style::STYLES.len()).contains(&c) => {
                self.cfg.style = style::STYLES[c - MENU_STYLE_BASE].0.into();
                // the styles paint their own background over the system material
                if style::Style::from_config(&self.cfg.style) != style::Style::Classic {
                    self.cfg.popup_opacity = "system".into();
                    self.popup.opacity = backdrop::Opacity::from_config(&self.cfg.popup_opacity);
                }
            }
            c if (MENU_OPACITY_BASE..MENU_OPACITY_BASE + POPUP_OPACITY.len()).contains(&c) => {
                self.cfg.popup_opacity = POPUP_OPACITY[c - MENU_OPACITY_BASE].0.into();
                self.popup.opacity = backdrop::Opacity::from_config(&self.cfg.popup_opacity);
            }
            c if (MENU_PROC_INTERVAL_BASE..MENU_PROC_INTERVAL_BASE + INTERVALS.len()).contains(&c) => {
                self.cfg.proc_update_ms = INTERVALS[c - MENU_PROC_INTERVAL_BASE].0;
                self.metrics.proc_interval_ms = self.cfg.proc_update_ms;
            }
            c if (MENU_INTERVAL_BASE..MENU_INTERVAL_BASE + INTERVALS.len()).contains(&c) => {
                self.cfg.update_ms = INTERVALS[c - MENU_INTERVAL_BASE].0;
                interval_changed = true;
            }
            c if (MENU_WIDGET_BASE..MENU_WIDGET_BASE + widgets::CATALOG.len()).contains(&c) => {
                widgets::toggle_widget(&mut self.cfg.widgets, widgets::CATALOG[c - MENU_WIDGET_BASE].1);
            }
            _ => return,
        }
        self.cfg.save();
        self.widgets = widgets::build(&self.cfg.widgets);
        self.sync_network_popup();
        if interval_changed {
            unsafe {
                SetTimer(Some(self.hidden), TIMER_ID, self.cfg.update_ms.max(250), None);
            }
        }
        if self.cfg.position == "left" {
            if let Some(tb) = &self.taskbar {
                tb.restore();
            }
        }
        self.tick();
    }
}

