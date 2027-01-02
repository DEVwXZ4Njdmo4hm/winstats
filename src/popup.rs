//! Click popup: a top-level layered window anchored to the clicked widget
//! showing details for that module. Content is drawn with the same Canvas as the strip.

use crate::canvas::{Canvas, Color, FW_NORMAL, FW_SEMIBOLD, FontSpec, RED, YELLOW};
use crate::metrics::MetricsData;
use crate::metrics::net_process::Status as NetStatus;
use crate::metrics::processes::ProcInfo;
use crate::metrics::sysinfo::Smt;
use std::collections::VecDeque;
use crate::util::{format_bytes, format_bytes_rate, format_net_rate, pcwstr, unit, wide};
use crate::i18n::{t, tf};
use crate::widgets::{Kind, Theme};
use std::time::Instant;
use windows::Win32::UI::WindowsAndMessaging::{KillTimer, SetTimer};
use windows::Win32::Foundation::{HINSTANCE, HWND, RECT};
use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint, GetDC, GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromRect, PAINTSTRUCT, ReleaseDC};
use windows::Win32::UI::WindowsAndMessaging::*;

#[path = "popup_battery.rs"]
mod battery_view;
#[path = "popup_cards.rs"]
pub mod cards;
#[path = "popup_chart.rs"]
pub mod chart_window;

// Popup sizes are in DIPs. The taskbar's font_scale does not affect the popup.
const WIDTH_DIP: f32 = 300.0;
const PAD_DIP: f32 = 14.0;
const TITLE_DIP: f32 = 15.0;
const BODY_DIP: f32 = 11.0;
const CAPTION_DIP: f32 = 9.5;
const ROW_GAP_DIP: f32 = 3.0;
const RADIUS_DIP: f32 = 8.0;
const CARD_SIDE_DIP: f32 = 6.0;
const CARD_TOP_DIP: f32 = 6.0;
const CARD_BOTTOM_DIP: f32 = 4.0;
const CARD_GAP_DIP: f32 = 6.0;
const SHADOW_DIP: f32 = 14.0;

pub const DOWN: Color = Color::rgb(0x2E, 0x9C, 0xF6);
pub const UP: Color = Color::rgb(0xF4, 0x43, 0x36);
pub const READ: Color = Color::rgb(0x9C, 0x6A, 0xF6);
pub const WRITE: Color = Color::rgb(0xFF, 0x98, 0x00);

/// timer id of the copy flash on the popup window
pub const COPY_TIMER: usize = 7;
/// timer id of the power-flow animation frames (battery popup)
pub const ANIM_TIMER: usize = 8;
/// One frame per tick of Windows' 15.6 ms timer: about 64 frames a second (16 would round up
/// to every second tick, 32 frames). The motion is time-based, so the frames' small jitter
/// does not show.
const ANIM_FRAME_MS: u32 = 15;
/// process rows kept when a popup has to shrink to fit the screen
const MIN_ROWS: usize = 3;

/// Fit the list before drawing it. Use the same 22 DIP reduction step as the
/// old second layout pass, but don't allocate a canvas for all configured rows.
fn process_row_count(requested: usize, room: i32, row_h: i32, step: i32) -> usize {
    let n = requested.clamp(1, u32::MAX as usize);
    // Both factors are at most 32 bits on this x64 build.
    let excess = (n * row_h as usize).saturating_sub(room.max(0) as usize);
    let remove = excess.div_ceil(step.min(row_h) as usize);
    n.saturating_sub(remove).max(MIN_ROWS).min(n)
}

/// popup width of the battery module, which carries the power-flow diagram
const BATTERY_WIDTH_DIP: f32 = 780.0;
const COPY_FLASH_SECS: f32 = 0.8;
/// frames of a held chart catching up after the mouse left it
pub const CHART_TIMER: usize = 9;
const CATCH_UP_SECS: f32 = 0.5;

/// The history charts as they were when the mouse came onto one: they stand still under the
/// mouse (the rows keep updating), and when it leaves they scroll the skipped samples in.
#[derive(Default)]
struct ChartHold {
    /// `MetricsData::samples` when the hold began
    at: u64,
    cpu: VecDeque<f32>,
    mem: VecDeque<f32>,
    gpu: VecDeque<f32>,
    vram: VecDeque<f32>,
    npu: VecDeque<f32>,
    npu_mem: VecDeque<f32>,
    net: VecDeque<(f32, f32)>,
    disk: VecDeque<(f32, f32)>,
    /// the mouse left: when, and how many samples were skipped by then
    release: Option<(Instant, usize)>,
}

impl ChartHold {
    /// Capture just the active module. Rendering a held chart still reads live labels,
    /// process lists and device metadata without cloning the metrics on each mouse move.
    fn new(m: &MetricsData, kind: Kind) -> Self {
        Self::default().frame(m, kind, 0)
    }

    /// Build an intermediate frame only while catching up to live samples.
    fn frame(&self, m: &MetricsData, kind: Kind, behind: usize) -> Self {
        let skipped = m.samples.saturating_sub(self.at) as usize;
        let mut frame = Self { at: m.samples.saturating_sub(behind as u64), ..Default::default() };
        match kind {
            Kind::Cpu => frame.cpu = held(&self.cpu, &m.cpu_history, skipped, behind),
            Kind::Gpu => {
                frame.gpu = held(&self.gpu, &m.gpu_history, skipped, behind);
                frame.vram = held(&self.vram, &m.vram_history, skipped, behind);
            }
            Kind::Mem => frame.mem = held(&self.mem, &m.mem_history, skipped, behind),
            Kind::Npu => {
                frame.npu = held(&self.npu, &m.npu_history, skipped, behind);
                frame.npu_mem = held(&self.npu_mem, &m.npu_mem_history, skipped, behind);
            }
            Kind::Net => frame.net = held(&self.net, &m.net_history, skipped, behind),
            Kind::Disk => frame.disk = held(&self.disk, &m.disk_history, skipped, behind),
            Kind::Battery => {}
        }
        frame
    }
}

/// The held history followed by the `skipped` samples that came since, seen through a window of
/// the held length that ends `behind` samples before the newest one.
fn held<T: Copy>(snap: &VecDeque<T>, live: &VecDeque<T>, skipped: usize, behind: usize) -> VecDeque<T> {
    if snap.is_empty() {
        return live.clone();
    }
    let skipped = skipped.min(live.len());
    let recent = live.iter().skip(live.len() - skipped);
    let start = skipped - behind.min(skipped);
    snap.iter().chain(recent).skip(start).take(snap.len()).copied().collect()
}

/// Geometry of the last drawn pie chart, in window coordinates, for hover hit-testing.
#[derive(Clone, Default)]
pub struct PieGeom {
    cx: f32,
    cy: f32,
    r: f32,
    /// (start, end) angles per slice, radians from 12 o'clock clockwise
    slices: Vec<(f32, f32)>,
}

/// What a click on a popup row does.
#[derive(Clone, Debug)]
pub enum Action {
    /// include / exclude a network interface (by alias) in the widget and the chart
    ToggleNet(String),
    /// include / exclude a physical disk (by model)
    ToggleDisk(String),
    /// a video adapter row: count it in the GPU load or not (by adapter name)
    SelectGpu(String),
    /// pin a process row (its icon becomes a kill button); the index is the row in the list
    LockProc(usize, crate::metrics::processes::ProcInfo),
    /// Terminate the displayed process only if its creation time still matches.
    KillProc(u32, i64),
    /// show / hide the download (true) or upload series in the network chart
    ToggleNetSeries(bool),
    /// put the text on the clipboard (IP, MAC)
    Copy(String),
    /// open / close an expandable block (CPU instruction list, disk details) by key
    Expand(String),
    /// show a row of a "More" fold with the fold closed too, or only with it open, by key
    ToggleRow(String),
    /// a row was dragged: the new order of the rows (all popups, see `merge_order`)
    MoveRows(Vec<String>),
    /// SYS (true) / USER (false) filter button of the process lists
    ProcFilter(bool),
    /// "Where the memory goes" as a pie (false) or one bar (true)
    MemBar(bool),
    /// the GPU process list by load (false) or by video memory (true)
    GpuSort(bool),
    /// open a URI (Windows settings pages)
    OpenUri(String),
    /// hours shown by the battery history charts
    BatteryRange(u32),
    /// keep the PC and screen awake
    KeepAwake(bool),
    /// screen-off timeout: on AC (true) or battery, seconds (0 = never)
    ScreenOff(bool, u32),
    /// a chart that shows a cursor at the mouse: redrawn on every mouse move over it
    Track,
}

/// A clickable row rectangle, in content coords.
#[derive(Clone)]
struct Hit {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    action: Action,
}

/// Tooltip text and its hover area in content coordinates.
#[derive(Clone)]
struct Tip {
    /// where the box goes horizontally (centred on it) instead of the left edge of the area:
    /// the chart value under the mouse follows the mouse
    ax: Option<i32>,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    font: FontSpec,
    text: String,
}

impl Tip {
    fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }
}

/// A row of a "More" fold, collected first and drawn in the user's order (`Ui::flush_fold`).
struct FRow {
    key: &'static str,
    /// shown with the fold closed
    on: bool,
    label: String,
    value: String,
    color: Color,
    extra: Extra,
}

impl FRow {
    fn colors(&self, t: &Theme, open: bool) -> (Color, Color) {
        if !open {
            return (t.dim, self.color);
        }
        if self.on {
            return (t.text, self.color);
        }
        if t.light {
            return (t.dim, self.color);
        }
        // On dark cards, dim ordinary details but preserve load and warning colours.
        let muted = t.text.alpha(0.55);
        (muted, if self.color == t.text { muted } else { self.color })
    }
}

/// What goes with a row of a "More" fold.
enum Extra {
    None,
    /// a load bar between the label and the value, 0..1
    Bar(f32),
    /// Translation key for a tooltip limited to the label.
    LabelTip(&'static str),
    /// hovering the row shows this
    Tip(String),
    /// a small word before the value saying what it is, and what hovering shows ("" = nothing)
    Tag(String, String),
    /// a click opens this URI; what hovering shows
    Link(&'static str, String),
}

/// Draggable fold row in content coordinates, spanning its column.
struct FoldHit {
    key: &'static str,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}

/// The mouse button went down on a row of a "More" fold: a click when it comes up in place,
/// a drag once the mouse moves.
struct Press {
    /// window coords of the press
    x: i32,
    y: i32,
    key: String,
    dragging: bool,
    /// mouse y in content coords
    cy: i32,
}

impl Press {
    fn on_row(rows: &[FoldHit], x: i32, y: i32, pad: i32, scroll: i32) -> Option<Self> {
        let (cx, cy) = (x - pad, y - pad + scroll);
        let row = rows.iter().find(|r| cx >= r.x && cx < r.x + r.w && cy >= r.y && cy < r.y + r.h)?;
        Some(Self { x, y, key: row.key.to_owned(), dragging: false, cy })
    }
}

/// "01:22", "1:05:09": a time span in minutes and seconds, with hours when it has any.
fn ago(secs: f32) -> String {
    let s = secs.max(0.0).round() as u64;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{:02}:{:02}", s / 60, s % 60)
    }
}

/// The sample of an `n`-long history drawn `dx` px into a `w` px wide chart, as `line_chart`
/// lays it out: a short history stretched across the width, a long one with its newest `w`
/// samples, one per column.
fn series_index(n: usize, w: i32, dx: i32) -> Option<usize> {
    if n == 0 || w <= 0 {
        return None;
    }
    let dx = dx.clamp(0, w - 1) as usize;
    let w = w as usize;
    if n == 1 {
        Some(0)
    } else if n < w {
        Some(((dx * (n - 1)) as f32 / (w - 1).max(1) as f32).round() as usize)
    } else {
        Some(n - w + dx)
    }
}

/// Where rows with these keys (in their default order) go given the user's `order`: listed keys
/// by their place in it, an unlisted one right after the listed row it follows by default.
/// Rows sharing a key (one per fan) stay together. Returns indices into `keys`.
fn arrange(keys: &[&str], order: &[String]) -> Vec<usize> {
    if order.is_empty() {
        return (0..keys.len()).collect();
    }
    let mut previous = None;
    let mut v = Vec::with_capacity(keys.len());
    for (i, &key) in keys.iter().enumerate() {
        let pos = order.iter().position(|k| k == key);
        previous = pos.or(previous);
        v.push((previous, pos.is_none(), i));
    }
    v.sort_unstable();
    v.into_iter().map(|(_, _, i)| i).collect()
}

/// The stored order after a drag: the shown rows in their new order, and every other key of the
/// old order (rows not shown now, the other popups) right after the key it followed before.
fn merge_order(old: &[String], shown: &[String]) -> Vec<String> {
    let mut out = shown.to_vec();
    for (i, k) in old.iter().enumerate() {
        if out.contains(k) {
            continue;
        }
        let at = old[..i].iter().rev().find_map(|p| out.iter().position(|o| o == p)).map_or(0, |p| p + 1);
        out.insert(at, k.clone());
    }
    out
}

/// Where a dragged row would land: the slot among the other rows and the y
/// of the line that shows it.
fn drop_slot(rows: &[FoldHit], key: &str, y: i32) -> (usize, i32) {
    let (mut n, mut line) = (0, y);
    for row in rows.iter().filter(|r| r.key != key) {
        if y <= row.y + row.h / 2 {
            return (n, row.y);
        }
        n += 1;
        line = row.y + row.h;
    }
    (n, line)
}

/// A pinned process row: keeps showing this process (the last known values once it drops out of
/// the top list) and offers the kill button in place of the icon.
struct Lock {
    row: usize,
    snap: crate::metrics::processes::ProcInfo,
}

/// Keep pins when a process drops out of the top list, but discard them when
/// Windows reuses its PID. An unknown creation time never enables termination.
fn reused_pid(p: &crate::metrics::processes::ProcInfo, list: &[crate::metrics::processes::ProcInfo]) -> bool {
    list.iter().any(|q| q.pid == p.pid && q.create_time != p.create_time)
}

pub struct Popup {
    pub hwnd: HWND,
    /// hovered pie slice, highlighted on the next render
    pub hover: Option<usize>,
    pie: Option<PieGeom>,
    /// truncated labels of the last render, in content coords
    tips: Vec<Tip>,
    /// clickable rows of the last render, in content coords
    hits: Vec<Hit>,
    /// text just copied to the clipboard and when: its segment lights up for a moment
    copied: Option<(String, Instant)>,
    /// pinned process rows
    locks: Vec<Lock>,
    /// expandable blocks the user opened ("more:cpu", "disk:<model>")
    expanded: std::collections::HashSet<String>,
    /// SYS / USER filter of the process lists, as configured (drawn on the section header)
    pub proc_filter: (bool, bool),
    /// Display the memory breakdown as a stacked bar instead of a pie.
    pub mem_bar: bool,
    /// the GPU process list by video memory, as configured
    pub gpu_by_vram: bool,
    /// Rows moved into or out of the "More" folds.
    pub rows_flipped: std::collections::HashSet<String>,
    /// Custom order of the fold rows.
    pub row_order: Vec<String>,
    /// Fold rows of the last render.
    frows: Vec<FoldHit>,
    /// the mouse button is down on a fold row
    press: Option<Press>,
    /// history charts of the last render (content coords): the mouse over one shows its values
    charts: Vec<(i32, i32, i32, i32)>,
    /// the mouse was over a chart at the last move
    in_chart: bool,
    /// the charts stand still while the mouse is over one, then catch up
    hold: Option<ChartHold>,
    /// the process list as shown when the mouse entered it: rows keep their places while the
    /// mouse is over the list so a click lands on the row that was aimed at
    frozen: Option<Vec<crate::metrics::processes::ProcInfo>>,
    /// index of the hit under the mouse; a change redraws (hover highlights)
    hit_hover: Option<usize>,
    /// mouse position in content coords while it is over the popup
    mouse: Option<(i32, i32)>,
    /// hovered truncated label, drawn as a tooltip on the next render
    tip: Option<usize>,
    /// content offset inside the window (set by render)
    pad: i32,
    canvas: Canvas,
    content: Canvas,
    /// executable icons for the process lists
    icons: crate::procicon::IconCache,
    /// layered window under the popup carrying its soft shadow (the non-layered modes cannot
    /// paint outside their own rectangle); transparent to the mouse, never activated
    shadow: HWND,
    shadow_canvas: Canvas,
    pub kind: Option<Kind>,
    /// index of the strip widget the popup belongs to: a click on it closes the popup, a click
    /// on another widget of the same module just hands the popup over
    widget: Option<usize>,
    pub visible: bool,
    pub hidden_at: Option<Instant>,
    anchor: RECT,
    tray: RECT,
    light: bool,
    /// height fixed while the popup stays open, so content changes do not make it jump
    locked_h: i32,
    /// Physical pixels per layout unit for the currently displayed card.
    layout_scale: f32,
    /// what the fixed height was computed for: row counts that change the layout (an adapter
    /// or a drive came or went); a change lets the height be recomputed
    shape: Option<(Kind, usize, usize, usize)>,
    /// how the window background is drawn: DWM acrylic or the self-drawn layered card
    /// the best background this Windows offers (Layered when DWM refused)
    native: crate::backdrop::Mode,
    /// the background in use: `native`, or the accent policy for "more transparent"
    backdrop: crate::backdrop::Mode,
    /// what the DWM background was last set up for: mode, dark theme, opacity
    applied: Option<(crate::backdrop::Mode, bool, crate::backdrop::Opacity)>,
    /// background opacity from the menu
    pub opacity: crate::backdrop::Opacity,
    /// for re-creating the window: DWM does not take a backdrop change on a window that has had one
    hinstance: HINSTANCE,
    class: String,
    /// power-flow bands of the last render, redrawn alone by the animation frames
    anim: Option<battery_view::FlowAnim>,
    /// content and window pixels under the bands, without them
    anim_bg_content: Vec<u32>,
    anim_bg_canvas: Vec<u32>,
    /// where the band rectangle lands in the window canvas
    anim_at: (i32, i32),
    anim_running: bool,
    anim_epoch: Instant,
    /// the flow bands' continuous motion (battery popup)
    motion: battery_view::FlowMotion,
    /// content scrolled out at the top (px), the most it can be, and the visible content height
    scroll: i32,
    max_scroll: i32,
    view_h: i32,
    /// frames, paint seconds, present seconds, since
    anim_stats: (u32, f64, f64, Instant),
    /// full redraws and their seconds since the last stats line
    render_stats: (u32, f64),
    /// window position of the last render (layered windows are presented there)
    win_pos: (i32, i32),
}

/// The popup window with the background for `opacity`; returns it with the mode in use and the
/// native mode, which drops to Layered when DWM refuses every backdrop.
fn create_window(hinstance: HINSTANCE, class: &str, native: crate::backdrop::Mode, opacity: crate::backdrop::Opacity) -> Option<(HWND, crate::backdrop::Mode, crate::backdrop::Mode)> {
    use crate::backdrop::{Mode, apply, mode_for};
    let cls = wide(class);
    let title = wide("winstats popup");
    let want = mode_for(native, opacity);
    let layered = if want == Mode::Layered { WS_EX_LAYERED } else { WINDOW_EX_STYLE(0) };
    // DWM gives a backdrop only to framed windows; the frame itself is cut away in WM_NCCALCSIZE
    let style = if want == Mode::Layered { WS_POPUP } else { WS_POPUP | WS_THICKFRAME };
    let hwnd = unsafe {
        CreateWindowExW(layered | WS_EX_TOOLWINDOW | WS_EX_TOPMOST, pcwstr(&cls), pcwstr(&title), style, 0, 0, 10, 10, None, None, Some(hinstance), None).ok()?
    };
    if want == Mode::Layered || apply(hwnd, want, false, opacity) {
        return Some((hwnd, want, native));
    }
    if want != native && apply(hwnd, native, false, opacity) {
        crate::log!("popup backdrop {want:?} refused, using {native:?}");
        return Some((hwnd, native, native));
    }
    crate::log!("popup backdrop {want:?} refused, falling back to a layered window");
    unsafe {
        SetWindowLongPtrW(hwnd, GWL_STYLE, WS_POPUP.0 as _);
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, (WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_TOPMOST).0 as _);
    }
    Some((hwnd, Mode::Layered, Mode::Layered))
}

impl Popup {
    pub fn apply_settings(&mut self, cfg: &crate::config::Config) {
        self.opacity = crate::backdrop::Opacity::from_config(&cfg.popup_opacity);
        self.proc_filter = (cfg.proc_show_system, cfg.proc_show_user);
        self.mem_bar = cfg.mem_breakdown_bar;
        self.gpu_by_vram = cfg.gpu_procs_by_vram;
        self.expanded = cfg.popup_more.iter().filter(|key| key.starts_with("more:")).cloned().collect();
        self.rows_flipped = cfg.popup_rows.iter().cloned().collect();
        self.row_order.clone_from(&cfg.popup_order);
    }

    pub fn new(hinstance: HINSTANCE, class: &str, opacity: crate::backdrop::Opacity) -> Option<Self> {
        let (hwnd, backdrop, native) = create_window(hinstance, class, crate::backdrop::mode(), opacity)?;
        let shadow = unsafe {
            let cls = wide("WinStatsShadow");
            CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                pcwstr(&cls),
                pcwstr(&cls),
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
            .unwrap_or_default()
        };
        Some(Self {
            hwnd,
            shadow,
            shadow_canvas: Canvas::new(),
            hinstance,
            class: class.to_string(),
            native,
            backdrop,
            applied: None,
            opacity,
            canvas: Canvas::new(),
            content: Canvas::new(),
            icons: Default::default(),
            kind: None,
            widget: None,
            hover: None,
            pie: None,
            tips: Vec::new(),
            hits: Vec::new(),
            copied: None,
            locks: Vec::new(),
            expanded: Default::default(),
            proc_filter: (true, true),
            mem_bar: false,
            gpu_by_vram: false,
            rows_flipped: Default::default(),
            row_order: Vec::new(),
            frows: Vec::new(),
            press: None,
            charts: Vec::new(),
            in_chart: false,
            hold: None,
            frozen: None,
            hit_hover: None,
            mouse: None,
            tip: None,
            pad: 0,
            visible: false,
            hidden_at: None,
            anchor: RECT::default(),
            tray: RECT::default(),
            light: false,
            locked_h: 0,
            layout_scale: 1.0,
            shape: None,
            anim: None,
            anim_bg_content: Vec::new(),
            anim_bg_canvas: Vec::new(),
            anim_at: (0, 0),
            anim_running: false,
            anim_epoch: Instant::now(),
            motion: Default::default(),
            scroll: 0,
            max_scroll: 0,
            view_h: 0,
            anim_stats: (0, 0.0, 0.0, Instant::now()),
            render_stats: (0, 0.0),
            win_pos: (0, 0),
        })
    }

    /// Called from the strip's click handler. `anchor` and `tray` are screen rects.
    pub fn toggle(&mut self, kind: Kind, widget: usize, anchor: RECT, tray: RECT) -> bool {
        let just_hidden = self.hidden_at.is_some_and(|t| t.elapsed().as_millis() < 300);
        // "open" also covers the popup the click itself just deactivated (and so hid)
        let open = self.visible || just_hidden;
        let same = self.kind == Some(kind);
        if open && same && self.widget == Some(widget) {
            if self.visible {
                self.hide("toggle");
            }
            return false;
        }
        if open && same {
            // another widget of the same module: the popup stays where it is and now belongs
            // to that widget; re-shown in place when the click had deactivated it
            self.widget = Some(widget);
            if self.visible {
                return false;
            }
            self.visible = true;
            return true;
        }
        self.kind = Some(kind);
        self.widget = Some(widget);
        self.scroll = 0;
        self.anchor = anchor;
        self.tray = tray;
        self.visible = true;
        self.locked_h = 0;
        self.hover = None;
        self.pie = None;
        self.tips.clear();
        self.hits.clear();
        self.tip = None;
        self.hit_hover = None;
        self.mouse = None;
        if !same {
            self.locks.clear();
        }
        self.frozen = None;
        self.press = None;
        self.in_chart = false;
        self.end_hold();
        self.end_copy();
        true
    }

    /// Drop the held charts at once (another popup, the window hidden).
    fn end_hold(&mut self) {
        if self.hold.take().is_some() {
            unsafe {
                let _ = KillTimer(Some(self.hwnd), CHART_TIMER);
            }
        }
    }

    /// The mouse left the charts: let the held ones scroll the skipped samples in.
    fn release_hold(&mut self) {
        if let Some(h) = &mut self.hold && h.release.is_none() {
            h.release = Some((Instant::now(), 0));
            unsafe {
                SetTimer(Some(self.hwnd), CHART_TIMER, 15, None);
            }
        }
    }

    /// Light up the segment holding `text` (just copied); a timer redraws until the flash ends.
    pub fn flash_copied(&mut self, text: &str) {
        self.copied = Some((text.to_string(), Instant::now()));
        unsafe {
            SetTimer(Some(self.hwnd), COPY_TIMER, 30, None);
        }
    }

    fn end_copy(&mut self) {
        if self.copied.take().is_some() {
            unsafe {
                let _ = KillTimer(Some(self.hwnd), COPY_TIMER);
            }
        }
    }

    /// Progress of the copy flash in 0..1. Stop the timer once it has finished.
    fn copy_progress(&mut self) -> Option<(String, f32)> {
        let (text, at) = self.copied.clone()?;
        let p = at.elapsed().as_secs_f32() / COPY_FLASH_SECS;
        if p >= 1.0 {
            self.end_copy();
            return None;
        }
        Some((text, p))
    }

    /// The content changed shape (an interface came or went): let the next render pick a new
    /// height instead of keeping the one from when the popup opened.
    pub fn relayout(&mut self) {
        self.locked_h = 0;
    }

    /// Pin / unpin a process row (a click on the row).
    pub fn toggle_lock(&mut self, row: usize, p: crate::metrics::processes::ProcInfo) {
        if let Some(i) = self.locks.iter().position(|l| l.row == row) {
            self.locks.remove(i);
        } else {
            self.locks.retain(|l| l.snap.identity() != p.identity());
            self.locks.push(Lock { row, snap: p });
        }
    }

    /// Open or close an expandable block.
    pub fn toggle_expand(&mut self, key: String) {
        if !self.expanded.remove(&key) {
            self.expanded.insert(key);
        }
    }

    pub fn unlock(&mut self, pid: u32, create_time: i64) {
        self.locks.retain(|l| l.snap.identity() != (pid, create_time));
    }

    /// The mouse left the window: drop the hover state; true when a redraw is needed.
    pub fn mouse_leave(&mut self) -> bool {
        if self.in_chart {
            self.in_chart = false;
            self.release_hold();
        }
        let changed = self.mouse.is_some() || self.tip.is_some() || self.hover.is_some();
        self.mouse = None;
        self.tip = None;
        self.hover = None;
        self.hit_hover = None;
        self.frozen = None;
        changed
    }

    fn hit_at(&self, x: i32, y: i32) -> Option<&Hit> {
        let (cx, cy) = (x - self.pad, y - self.pad + self.scroll);
        if !self.in_view(y) {
            return None;
        }
        self.hits.iter().find(|h| cx >= h.x && cx < h.x + h.w && cy >= h.y && cy < h.y + h.h)
    }

    /// Something clickable under (x, y) in window coords.
    pub fn click_target(&self, x: i32, y: i32) -> bool {
        self.hit_at(x, y).is_some()
    }

    /// The action of the row under (x, y), if any.
    pub fn click(&self, x: i32, y: i32) -> Option<Action> {
        self.hit_at(x, y).map(|h| h.action.clone())
    }

    /// The button went down at (x, y), window coords: true when it is on a fold row, which
    /// then waits for `release` (a click) or a move (a drag).
    pub fn press(&mut self, x: i32, y: i32) -> bool {
        if !self.in_view(y) {
            return false;
        }
        let Some(press) = Press::on_row(&self.frows, x, y, self.pad, self.scroll) else { return false };
        self.press = Some(press);
        true
    }

    /// A row is being dragged.
    pub fn dragging(&self) -> bool {
        self.press.as_ref().is_some_and(|p| p.dragging)
    }

    /// The button came up: None when nothing was pressed; Some(action) after a press, the click
    /// of the pressed place or the new order after a drag (None inside when nothing changed).
    pub fn release(&mut self, x: i32, y: i32) -> Option<Option<Action>> {
        let p = self.press.take()?;
        if !p.dragging {
            return Some(self.click(p.x, p.y));
        }
        let _ = x;
        let (slot, _) = drop_slot(&self.frows, &p.key, y - self.pad + self.scroll);
        let mut shown: Vec<String> = Vec::new();
        for r in &self.frows {
            if r.key != p.key && !shown.iter().any(|key| key == r.key) {
                shown.push(r.key.to_owned());
            }
        }
        let before: Vec<_> = self.frows.iter().map(|r| r.key).collect();
        shown.insert(slot.min(shown.len()), p.key.clone());
        if shown == before {
            return Some(None);
        }
        Some(Some(Action::MoveRows(merge_order(&self.row_order, &shown))))
    }

    /// The mouse capture went away mid-press: true when a drag was showing (redraw).
    pub fn cancel_press(&mut self) -> bool {
        self.press.take().is_some_and(|p| p.dragging)
    }

    pub fn hide(&mut self, reason: &str) {
        if self.visible {
            let _ = reason;
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
                let _ = ShowWindow(self.shadow, SW_HIDE);
            }
            self.visible = false;
            self.hidden_at = Some(Instant::now());
            self.stop_anim();
            self.in_chart = false;
            self.end_copy();
            self.press = None;
            self.end_hold();
        }
    }

    /// Window y inside the visible content (not the padding a scrolled list runs under).
    fn in_view(&self, y: i32) -> bool {
        self.max_scroll == 0 || (y >= self.pad && y < self.pad + self.view_h)
    }

    /// Scroll about three rows per wheel notch, using the last rendered scale.
    pub fn scroll_wheel(&mut self, delta: i32) -> bool {
        let px = (-delta as f32 * (66.0 / 120.0) * self.layout_scale).round() as i32;
        let to = self.scroll.saturating_add(px).clamp(0, self.max_scroll);
        let moved = to != self.scroll;
        if moved && let Some((_, y)) = self.mouse.as_mut() {
            *y += to - self.scroll;
        }
        self.scroll = to;
        if moved {
            self.tip = None;
        }
        moved
    }

    pub fn mouse_move(&mut self, x: i32, y: i32) -> bool {
        let (cx, cy) = (x - self.pad, y - self.pad + self.scroll);
        let tip = self.tips.iter().position(|t| t.contains(cx, cy));
        let mut changed = false;
        // over a history chart every move shows another moment: redraw, and once more on leaving
        let in_chart = self.charts.iter().any(|&(x, y, w, h)| cx >= x && cx < x + w && cy >= y && cy < y + h);
        if in_chart || self.in_chart {
            changed = true;
        }
        if in_chart {
            // back onto a chart while it was catching up: the next render holds it afresh
            if self.hold.as_ref().is_some_and(|h| h.release.is_some()) {
                self.end_hold();
            }
        } else if self.in_chart {
            self.release_hold();
        }
        self.in_chart = in_chart;
        if let Some(p) = &mut self.press {
            // a few pixels of travel turn the press into a drag
            if !p.dragging && (y - p.y).abs() > (4.0 * self.layout_scale).round() as i32 {
                p.dragging = true;
            }
            if p.dragging && p.cy != cy {
                p.cy = cy;
                changed = true;
            }
        }
        if tip != self.tip {
            self.tip = tip;
            changed = true;
        }
        self.mouse = Some((cx, cy));
        let over = self.hits.iter().position(|h| cx >= h.x && cx < h.x + h.w && cy >= h.y && cy < h.y + h.h);
        if over != self.hit_hover {
            self.hit_hover = over;
            changed = true;
        }
        // a chart with a cursor follows the mouse
        if over.is_some_and(|i| matches!(self.hits[i].action, Action::Track)) {
            changed = true;
        }
        let hit = self.pie.as_ref().and_then(|p| {
            let dx = x as f32 + 0.5 - p.cx;
            let dy = (y + self.scroll) as f32 + 0.5 - p.cy;
            if (dx * dx + dy * dy).sqrt() > p.r + 2.0 {
                return None;
            }
            let mut a = dx.atan2(-dy);
            if a < 0.0 {
                a += std::f32::consts::PI * 2.0;
            }
            p.slices.iter().position(|(s, e)| a >= *s && a < *e)
        });
        if hit != self.hover {
            self.hover = hit;
            changed = true;
        }
        changed
    }

    /// Full text of the hovered truncated label in a small box above it (below when there is no
    /// room), drawn onto the content canvas.
    fn draw_tooltip(&mut self, t: &Theme, light: bool, content_w: i32) {
        let Some(tip) = self.tip.and_then(|i| self.tips.get(i)).cloned() else { return };
        let px = t.s(9.0);
        let py = t.s(6.0);
        // word-wrap to the popup width: the window cannot grow for the tooltip
        let max_w = content_w - px * 2;
        let mut lines: Vec<String> = Vec::new();
        let mut line = String::new();
        for word in tip.text.split(' ') {
            let candidate = if line.is_empty() { word.to_string() } else { format!("{line} {word}") };
            if line.is_empty() || self.content.measure_text(&candidate, tip.font).0 <= max_w {
                line = candidate;
            } else {
                lines.push(std::mem::replace(&mut line, word.to_string()));
            }
        }
        lines.push(line);
        let th = self.content.measure_text("X", tip.font).1;
        let tw = lines.iter().map(|l| self.content.measure_text(l, tip.font).0).max().unwrap_or(0);
        let w = (tw + px * 2).min(content_w);
        let h = th * lines.len() as i32 + py * 2;
        let gap = t.s(3.0);
        let x = tip.ax.map_or(tip.x, |a| a - w / 2).min(content_w - w).max(0);
        let y = if tip.y - h - gap >= 0 { tip.y - h - gap } else { tip.y + tip.h + gap };
        let bg = if light { Color::rgb(0xFF, 0xFF, 0xFF) } else { Color::rgb(0x2C, 0x2C, 0x2C) };
        let r = t.s(4.0) as f32;
        self.content.fill_round_rect(x, y, w, h, r, bg);
        self.content.stroke_round_rect_r(x, y, w, h, r, t.dim.alpha(0.5));
        for (i, l) in lines.iter().enumerate() {
            self.content.draw_text_clipped(l, x + px, y + py + th * i as i32, w - px * 2, tip.font, t.text);
        }
    }

    /// WM_PAINT of the DWM-backed window: put the last frame back.
    pub fn paint(&mut self) {
        unsafe {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(self.hwnd, &mut ps);
            if self.backdrop != crate::backdrop::Mode::Layered {
                self.canvas.paint_dc(hdc);
            }
            let _ = EndPaint(self.hwnd, &ps);
        }
    }

    pub fn render(&mut self, t: &Theme, light: bool, m: &MetricsData, first: bool) {
        let t_render = Instant::now();
        self.render_inner(t, light, m, first);
        self.render_stats.0 += 1;
        self.render_stats.1 += t_render.elapsed().as_secs_f64();
    }

    fn render_inner(&mut self, t: &Theme, light: bool, m: &MetricsData, first: bool) {
        let Some(kind) = self.kind else { return };
        if !self.visible {
            return;
        }
        if self.layout_scale != t.scale {
            self.scroll = (self.scroll as f32 * t.scale / self.layout_scale).round() as i32;
            self.layout_scale = t.scale;
            self.relayout();
            self.end_hold();
            self.mouse_leave();
        }
        // the mouse over a chart holds the charts; after it left they catch up, eased out
        if self.in_chart && self.hold.is_none() {
            self.hold = Some(ChartHold::new(m, kind));
        }
        let mut done = false;
        let behind = self.hold.as_mut().map(|h| {
            let skipped = m.samples.saturating_sub(h.at) as usize;
            match &mut h.release {
                None => skipped,
                Some((at, from)) => {
                    if *from == 0 {
                        *from = skipped;
                        if skipped == 0 {
                            done = true;
                            return 0;
                        }
                    }
                    let p = (at.elapsed().as_secs_f32() / CATCH_UP_SECS).min(1.0);
                    let remaining = ((*from as f32) * (1.0 - p).powi(3)).round() as usize;
                    done = remaining == 0;
                    remaining
                }
            }
        });
        if done {
            self.end_hold();
        }
        self.light = light;
        let pad = t.s(PAD_DIP);
        // Use the clicked widget for both layout and positioning. The popup may
        // still be on a different monitor from its previous use.
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let hm = unsafe { MonitorFromRect(&self.anchor, MONITOR_DEFAULTTONEAREST) };
        if !unsafe { GetMonitorInfoW(hm, &mut mi) }.as_bool() {
            self.hide("popup monitor unavailable");
            return;
        }
        let work_w = mi.rcWork.right - mi.rcWork.left;
        let work_h = mi.rcWork.bottom - mi.rcWork.top;
        let margin = t.s(8.0);
        let avail = (work_h - 2 * (margin + pad)).max(1);
        let w = match kind {
            Kind::Battery => t.s(BATTERY_WIDTH_DIP),
            _ => t.s(WIDTH_DIP),
        };
        // never wider than the screen
        let w = w.min(work_w - margin * 2).max(pad * 2 + 3);
        // the layered window gets no DWM shadow: a soft one is painted around the card instead
        let layered = self.native == crate::backdrop::Mode::Layered;
        let blur = t.s(SHADOW_DIP);
        let sh_dy = t.s(2.0);
        let sh = if layered { blur + sh_dy } else { 0 };
        if !layered {
            // system material <-> accent policy: only a new window takes the other one
            if crate::backdrop::mode_for(self.native, self.opacity) != self.backdrop {
                if let Some((hwnd, backdrop, native)) = create_window(self.hinstance, &self.class, self.native, self.opacity) {
                    unsafe {
                        let _ = DestroyWindow(self.hwnd);
                    }
                    (self.hwnd, self.backdrop, self.native) = (hwnd, backdrop, native);
                    self.applied = None;
                    // the timer died with the old window
                    self.anim_running = false;
                }
            }
            let key = (self.backdrop, !light, self.opacity);
            if self.applied != Some(key) {
                self.applied = Some(key);
                crate::backdrop::apply(self.hwnd, self.backdrop, !light, self.opacity);
            }
        }

        let shape = Some((kind, m.net_ifaces.len(), m.disks.len(), m.drives.len()));
        let shape_changed = shape != self.shape;
        if shape_changed {
            self.shape = shape;
            self.locked_h = 0;
        }
        // pass 1: content on a transparent canvas. The canvas grows to the layout (a fixed
        // height cut long popups off and left their reserved rows empty), and a popup that would
        // not fit on the screen shows fewer process rows instead of running off the bottom.
        let copied = self.copy_progress();
        let frame;
        let history = match (&self.hold, behind) {
            (Some(h), Some(b)) if b > 0 && b < m.samples.saturating_sub(h.at) as usize => {
                frame = h.frame(m, kind, b);
                Some(&frame)
            }
            (Some(h), Some(_)) if h.release.is_none() => Some(h),
            (Some(h), Some(b)) if b > 0 => Some(h),
            _ => None,
        };
        let phase = self.anim_epoch.elapsed().as_secs_f32();
        // Don't keep clearing a previous module's oversized canvas on every mouse move.
        let mut canvas_h = if !shape_changed && self.content.w == w - pad * 2 {
            self.content.h
        } else {
            t.s(900.0)
        };
        let mut attempt = 0;
        let end_y = loop {
            attempt += 1;
            self.content.resize(w - pad * 2, canvas_h);
            self.content.clear();
            let mut ui = Ui::new(&mut self.content, t, w - pad * 2, &mut self.icons, &mut self.locks, &mut self.frozen, &self.expanded, &self.rows_flipped, &self.row_order);
            ui.kind = kind;
            ui.mem_bar = self.mem_bar;
            ui.hover = self.hover;
            ui.proc_filter = self.proc_filter;
            ui.gpu_by_vram = self.gpu_by_vram;
            ui.mouse = self.mouse;
            ui.copied = copied.clone();
            ui.phase = phase;
            ui.available_h = avail;
            ui.history = history;
            ui.time_from(m);
            ui.drag = self.press.as_ref().filter(|p| p.dragging).map(|p| (p.key.clone(), p.cy));
            draw_kind(&mut ui, kind, m);
            // layout cursor, not painted pixels: reserved (empty) rows count too
            let y = ui.y;
            if y > canvas_h && attempt < 10 {
                canvas_h = y + t.s(16.0);
                continue;
            }
            self.anim = ui.anim.take();
            self.anim_bg_content = std::mem::take(&mut ui.anim_bg);
            // pie geometry from content coords to window coords
            self.pie = ui.pie.take().map(|mut p| {
                p.cx += (sh + pad) as f32;
                p.cy += (sh + pad) as f32;
                p
            });
            self.tips = std::mem::take(&mut ui.tips);
            self.hits = std::mem::take(&mut ui.hits);
            // the fold rows drawn, for dragging them
            self.frows = std::mem::take(&mut ui.frows);
            self.charts = std::mem::take(&mut ui.charts);
            break y;
        };
        self.pad = sh + pad;
        // the bands come off the content: they are drawn straight into the window below, at the
        // running motion's state (a render does not restart them). Under a tooltip they stay in
        // the content, so the tooltip covers them.
        if let Some(a) = self.anim.as_ref() {
            self.motion.retarget(a);
            self.content.put_region(a.x, a.y, a.w, a.h, &self.anim_bg_content);
            if !self.anim_in_view(a) {
                battery_view::paint_smooth(&mut self.content, a, &mut self.motion, (0.0, 0.0));
            }
        }
        // A graph's tooltip is generated during this draw and may not have
        // existed on the preceding mouse move. Resolve it against this frame.
        self.tip = self.mouse.and_then(|(mx, my)| self.tips.iter().position(|t| t.contains(mx, my)));
        self.draw_tooltip(t, light, w - pad * 2);
        let content_h = end_y.max(self.content.used_height()).max(t.s(40.0));
        // Keep a stable height while open. Scroll any overflow inside the work area.
        let h = (content_h + pad * 2).max(self.locked_h).min(avail + pad * 2);
        self.locked_h = h;
        self.view_h = h - pad * 2;
        self.max_scroll = (content_h - self.view_h).max(0);
        self.scroll = self.scroll.clamp(0, self.max_scroll);

        // pass 2: background + content
        self.canvas.resize(w + sh * 2, h + sh * 2);
        self.canvas.clear();
        // the style's own tint, else the opacity setting's theme fill
        let (tint, overlay) = match t.style.popup_fill(light) {
            Some((c, a)) => (c, a),
            None => (if light { Color::rgb(0xF9, 0xF9, 0xF9) } else { Color::rgb(0x20, 0x20, 0x20) }, self.opacity.overlay()),
        };
        let card = |a: u8| Color { a, ..tint };
        let bg = card(self.opacity.card_alpha().max((overlay * 255.0).round() as u8));
        let r = t.s(RADIUS_DIP) as f32;
        if self.backdrop == crate::backdrop::Mode::System && overlay > 0.0 {
            // the system material cannot be thickened: a theme fill over it does that
            self.canvas.fill_rect(0, 0, w, h, card((overlay * 255.0).round() as u8));
        }
        if layered {
            // like the DWM one: just a faint wide halo, no dark rim
            let shadow = Color::rgba(0, 0, 0, if light { 26 } else { 70 });
            self.canvas.fill_shadow(sh, sh, w, h, r, blur as f32, sh_dy, shadow);
            self.canvas.fill_round_rect(sh, sh, w, h, r, bg);
            self.canvas.stroke_round_rect_r(sh, sh, w, h, r, t.dim.alpha(0.35));
        }
        // the visible part of the content (all of it unless it scrolls)
        self.canvas.blit_rect(&self.content, 0, self.scroll, w - pad * 2, self.view_h, sh + pad, sh + pad);
        if self.max_scroll > 0 {
            // a thin scroll bar in the right padding
            let track = self.view_h;
            let thumb = (track as i64 * track as i64 / (content_h as i64).max(1)) as i32;
            let ty = sh + pad + ((track - thumb) as i64 * self.scroll as i64 / self.max_scroll.max(1) as i64) as i32;
            let bw = t.s(3.0);
            self.canvas.fill_round_rect(sh + w - pad / 2 - bw / 2, ty, bw, thumb.max(t.s(24.0)), bw as f32 / 2.0, t.dim.alpha(0.5));
        }
        if let Some(a) = self.anim.as_ref() {
            // the finished window under the bands (without them): each frame copies it back and
            // draws the bands on it, no blending of the whole area again
            self.anim_at = (sh + pad + a.x, sh + pad + a.y - self.scroll);
            self.anim_bg_canvas = self.canvas.copy_region(self.anim_at.0, self.anim_at.1, a.w, a.h);
            if self.anim_in_view(a) {
                let off = ((self.anim_at.0 - a.x) as f32, (self.anim_at.1 - a.y) as f32);
                battery_view::paint_smooth(&mut self.canvas, a, &mut self.motion, off);
            }
        }

        // position: above (or below) the taskbar, centred on the clicked widget
        let mon = mi.rcMonitor;
        let tray_vertical = self.tray.bottom - self.tray.top > self.tray.right - self.tray.left;
        let (x, y) = if tray_vertical {
            // taskbar at the left or right edge: beside it, centred on the clicked widget
            let cy = (self.anchor.top + self.anchor.bottom) / 2;
            let y = (cy - h / 2).clamp(mon.top + margin, (mon.bottom - margin - h).max(mon.top + margin));
            let x = if self.tray.left > mon.left + 10 { self.tray.left - w - margin } else { self.tray.right + margin };
            (x, y)
        } else {
            let cx = (self.anchor.left + self.anchor.right) / 2;
            let x = (cx - w / 2).clamp(mon.left + margin, (mon.right - margin - w).max(mon.left + margin));
            let y = if self.tray.top > mon.top + 10 { self.tray.top - h - margin } else { self.tray.bottom + margin };
            (x, y)
        };

        unsafe {
            let flags = if first { SWP_SHOWWINDOW } else { SWP_SHOWWINDOW | SWP_NOACTIVATE };
            let (x, y) = (x - sh, y - sh);
            self.win_pos = (x, y);
            let _ = SetWindowPos(self.hwnd, Some(HWND_TOPMOST), x, y, w + sh * 2, h + sh * 2, flags);
            if layered {
                if let Err(e) = self.canvas.present_at(self.hwnd, x, y) {
                    crate::log!("popup UpdateLayeredWindow failed: {e}");
                }
            } else {
                let hdc = GetDC(Some(self.hwnd));
                self.canvas.paint_dc(hdc);
                ReleaseDC(Some(self.hwnd), hdc);
                // the Windows 11 transient backdrop brings the faint flyout shadow of its own;
                // the Windows 10 accent policy does not, so a faint one goes into the layered
                // window underneath
                if self.backdrop == crate::backdrop::Mode::Accent {
                    let halo = blur + sh_dy;
                    let shadow = Color::rgba(0, 0, 0, if light { 16 } else { 48 });
                    self.shadow_canvas.resize(w + halo * 2, h + halo * 2);
                    self.shadow_canvas.clear();
                    self.shadow_canvas.fill_shadow(halo, halo, w, h, r, blur as f32, sh_dy, shadow);
                    let _ = SetWindowPos(self.shadow, Some(self.hwnd), x - halo, y - halo, w + halo * 2, h + halo * 2, SWP_NOACTIVATE | SWP_SHOWWINDOW);
                    if let Err(e) = self.shadow_canvas.present_at(self.shadow, x - halo, y - halo) {
                        crate::log!("shadow UpdateLayeredWindow failed: {e}");
                    }
                } else {
                    let _ = ShowWindow(self.shadow, SW_HIDE);
                }
            }
            if first {
                let _ = SetForegroundWindow(self.hwnd);
            }
        }
        // frames only while something flows and motion is welcome
        let want = t.animate && self.anim.as_ref().is_some_and(|a| self.anim_in_view(a) && (a.moving() || self.motion.gliding()));
        if want && !self.anim_running {
            self.anim_running = unsafe { SetTimer(Some(self.hwnd), ANIM_TIMER, ANIM_FRAME_MS, None) != 0 };
        } else if !want {
            self.stop_anim();
        }
    }

    /// The bands can be drawn straight into the window: no tooltip over them, fully in view.
    fn anim_in_view(&self, a: &battery_view::FlowAnim) -> bool {
        self.tip.is_none() && (self.max_scroll == 0 || (a.y >= self.scroll && a.y + a.h <= self.scroll + self.view_h))
    }

    fn stop_anim(&mut self) {
        if self.anim_running {
            self.anim_running = false;
            unsafe {
                let _ = KillTimer(Some(self.hwnd), ANIM_TIMER);
            }
        }
    }

    /// One animation frame: put back the pixels under the flow bands, draw the bands at the new
    /// phase and present. The rest of the popup is not touched.
    pub fn animate(&mut self) {
        let Some(a) = self.anim.as_ref() else {
            self.stop_anim();
            return;
        };
        if !self.visible {
            self.stop_anim();
            return;
        }
        // a tooltip may cover the bands, or they are scrolled partly out: keep the frame still
        if !self.anim_in_view(a) || (!a.moving() && !self.motion.gliding()) {
            self.stop_anim();
            return;
        }
        let t0 = Instant::now();
        let (cx, cy) = self.anim_at;
        self.canvas.put_region(cx, cy, a.w, a.h, &self.anim_bg_canvas);
        battery_view::paint_smooth(&mut self.canvas, a, &mut self.motion, ((cx - a.x) as f32, (cy - a.y) as f32));
        let t1 = Instant::now();
        // only the bands' rect goes to the screen, not the whole popup
        unsafe {
            if self.native == crate::backdrop::Mode::Layered {
                let _ = self.canvas.present_region(self.hwnd, self.win_pos.0, self.win_pos.1, cx, cy, a.w, a.h);
            } else {
                let hdc = GetDC(Some(self.hwnd));
                self.canvas.paint_dc_region(hdc, cx, cy, a.w, a.h);
                ReleaseDC(Some(self.hwnd), hdc);
            }
        }
        // frame cost, logged every 5 s while animating
        let st = &mut self.anim_stats;
        st.0 += 1;
        st.1 += (t1 - t0).as_secs_f64();
        st.2 += t1.elapsed().as_secs_f64();
        if st.3.elapsed().as_secs() >= 5 {
            let secs = st.3.elapsed().as_secs_f64();
            let rs = self.render_stats;
            crate::log!("anim: {:.0} fps, paint {:.2} ms, present {:.2} ms per frame, area {}x{}; {} redraws of {:.1} ms", st.0 as f64 / secs, st.1 * 1000.0 / st.0 as f64, st.2 * 1000.0 / st.0 as f64, a.w, a.h, rs.0, rs.1 * 1000.0 / rs.0.max(1) as f64);
            self.render_stats = (0, 0.0);
            *st = (0, 0.0, 0.0, Instant::now());
        }
    }
}

// ---------------------------------------------------------------- layout helper

struct Ui<'a> {
    c: &'a mut Canvas,
    t: &'a Theme,
    w: i32,
    y: i32,
    hover: Option<usize>,
    pie: Option<PieGeom>,
    tips: Vec<Tip>,
    hits: Vec<Hit>,
    icons: &'a mut crate::procicon::IconCache,
    /// left offset of row labels (room for an icon in the process lists)
    indent: i32,
    locks: &'a mut Vec<Lock>,
    frozen: &'a mut Option<Vec<crate::metrics::processes::ProcInfo>>,
    expanded: &'a std::collections::HashSet<String>,
    proc_filter: (bool, bool),
    mem_bar: bool,
    kind: Kind,
    /// left edge of the content (`w` wide): moved in while a card is drawn
    x0: i32,
    /// the padding of the card being drawn, for graphs that reach its edges
    inset: i32,
    /// Only the graph data is held. All other fields come from live metrics.
    history: Option<&'a ChartHold>,
    /// Number of samples up to the newest one drawn.
    samples: u64,
    /// the GPU process list by video memory
    gpu_by_vram: bool,
    /// mouse position in content coords, when over the popup
    mouse: Option<(i32, i32)>,
    /// text just copied and the flash progress 0..1
    copied: Option<(String, f32)>,
    /// animated flow bands drawn by this render (battery popup)
    anim: Option<battery_view::FlowAnim>,
    /// content pixels under the bands before they were drawn
    anim_bg: Vec<u32>,
    /// animation clock, seconds
    phase: f32,
    /// Visible content height, independent of the backing canvas used for scrolling.
    available_h: i32,
    /// rows of the "More" folds moved from their default place
    flipped: &'a std::collections::HashSet<String>,
    /// the "More" fold of the popup being drawn is open: every `frow` shows, a click on a label
    /// moves the row between the folded and the open view
    fold_open: bool,
    /// fold rows collected for `flush_fold`
    fold: Vec<FRow>,
    /// the user's order of the fold rows
    order: &'a [String],
    /// the fold row being dragged and the mouse y (content coords)
    drag: Option<(String, i32)>,
    /// Fold rows drawn (rows sharing a key as one).
    frows: Vec<FoldHit>,
    /// history charts drawn, for the values under the mouse
    charts: Vec<(i32, i32, i32, i32)>,
    /// the area of the graph box drawn last
    last_chart: (i32, i32, i32, i32),
    /// how long ago a chart's sample was: (seconds since the newest, seconds per sample)
    ages: (f32, f32),
}

impl<'a> Ui<'a> {
    #[allow(clippy::too_many_arguments)]
    fn new(
        c: &'a mut Canvas,
        t: &'a Theme,
        w: i32,
        icons: &'a mut crate::procicon::IconCache,
        locks: &'a mut Vec<Lock>,
        frozen: &'a mut Option<Vec<crate::metrics::processes::ProcInfo>>,
        expanded: &'a std::collections::HashSet<String>,
        flipped: &'a std::collections::HashSet<String>,
        order: &'a [String],
    ) -> Self {
        let available_h = c.h;
        Ui {
            c,
            t,
            w,
            y: 0,
            hover: None,
            pie: None,
            tips: Vec::new(),
            hits: Vec::new(),
            icons,
            indent: 0,
            locks,
            frozen,
            expanded,
            proc_filter: (true, true),
            mem_bar: false,
            kind: Kind::Cpu,
            x0: 0,
            inset: 0,
            history: None,
            samples: 0,
            gpu_by_vram: false,
            mouse: None,
            copied: None,
            anim: None,
            anim_bg: Vec::new(),
            phase: 0.0,
            available_h,
            flipped,
            fold_open: false,
            fold: Vec::new(),
            order,
            drag: None,
            frows: Vec::new(),
            charts: Vec::new(),
            last_chart: (0, 0, 0, 0),
            ages: (0.0, 1.0),
        }
    }

    /// Where `m`'s samples are in time, for the values under the mouse.
    fn time_from(&mut self, m: &MetricsData) {
        self.samples = self.history.map_or(m.samples, |h| h.at);
        let step = if m.sample_ms > 0.0 { m.sample_ms / 1000.0 } else { 1.0 };
        let lag = m.samples.saturating_sub(self.samples) as f32;
        self.ages = (m.sample_age(1, 0) + lag * step, step);
    }
}

impl Ui<'_> {
    fn font(&self, dip: f32, weight: i32) -> FontSpec {
        FontSpec { px: self.t.s(dip), weight }
    }

    /// Text clipped to `max_w` with an ellipsis; a clipped label is remembered so hovering it
    /// shows the full text.
    fn clipped(&mut self, text: &str, x: i32, y: i32, max_w: i32, font: FontSpec, c: Color) -> (i32, i32) {
        let (tw, th) = self.c.measure_text(text, font);
        if tw > max_w {
            self.tips.push(Tip { ax: None, x, y, w: max_w.max(1), h: th, font, text: text.to_string() });
        }
        self.c.draw_text_clipped(text, x, y, max_w, font, c)
    }

    fn space(&mut self, dip: f32) {
        self.y += self.t.s(dip);
    }

    /// The mouse is inside this rectangle.
    fn over(&self, x: i32, y: i32, w: i32, h: i32) -> bool {
        self.mouse.is_some_and(|(mx, my)| mx >= x && mx < x + w && my >= y && my < y + h)
    }

    /// A card around what `f` draws; nothing at all when `f` draws nothing.
    fn card(&mut self, f: impl FnOnce(&mut Self)) {
        self.card_to(false, f);
    }

    /// `card`; with `bleed` its last part (a graph) reaches the bottom edge.
    fn card_to(&mut self, bleed: bool, f: impl FnOnce(&mut Self)) {
        let top = self.y;
        let pad = self.t.s(CARD_SIDE_DIP);
        let was = self.inset;
        self.y += self.t.s(CARD_TOP_DIP);
        self.x0 += pad;
        self.w -= pad * 2;
        self.inset = pad;
        let start = self.y;
        f(self);
        self.x0 -= pad;
        self.w += pad * 2;
        self.inset = was;
        if self.y == start {
            self.y = top;
            return;
        }
        // A graph touching the bottom leaves only the one-pixel card border.
        self.y += if bleed { 1 } else { self.t.s(CARD_BOTTOM_DIP) };
        let (fill, stroke) = self.t.style.card(self.t.light);
        self.c.under_round_rect(self.x0, top, self.w, self.y - top, self.t.s(4.0) as f32, fill, Some(stroke.unwrap_or(self.t.dim.alpha(0.2))));
        self.space(CARD_GAP_DIP);
    }

    /// A thin line across a card between two groups of rows.
    fn divider(&mut self) {
        self.c.fill_rect(self.x0, self.y, self.w, 1, self.t.text.alpha(0.09));
        self.y += 1 + self.t.s(5.0);
    }

    fn title(&mut self, title: &str, subtitle: &str) {
        self.title_r(title, subtitle, "");
    }

    /// Title, optional value on the right, and a small subtitle below.
    fn title_r(&mut self, title: &str, subtitle: &str, right: &str) {
        let f = self.font(TITLE_DIP, FW_SEMIBOLD);
        let h = self.c.measure_text("Xg", f).1;
        let mut edge = self.x0 + self.w;
        if !right.is_empty() {
            let fr = self.font(CAPTION_DIP, FW_NORMAL);
            let (rw, rh) = self.c.measure_text(right, fr);
            self.c.draw_text(right, edge - rw, self.y + (h - rh) / 2, fr, self.t.dim);
            edge -= rw + self.t.s(8.0);
        }
        self.clipped(title, self.x0, self.y, edge - self.x0, f, self.t.text);
        self.y += h;
        if !subtitle.is_empty() {
            let f = self.font(CAPTION_DIP, FW_NORMAL);
            let (_, h) = self.clipped(subtitle, self.x0, self.y, self.w, f, self.t.dim);
            self.y += h;
        }
        self.space(10.0);
    }

    /// Title over several devices: one goes into the subtitle, more become a card of rows (left,
    /// right, left colour, click action), the bright ones marked.
    fn title_list(&mut self, title: &str, right: &str, lines: &[(String, String, Color, Option<Action>)]) {
        if let [(left, value, ..)] = lines {
            self.title_r(title, left, if right.is_empty() { value } else { right });
            return;
        }
        self.title_r(title, "", right);
        self.card(|ui| {
            let f = ui.font(CAPTION_DIP, FW_NORMAL);
            for (left, value, color, action) in lines {
                let (vw, lh) = ui.c.measure_text(value, f);
                let lh = if value.is_empty() { ui.c.measure_text(left, f).1 } else { lh };
                let start = ui.y;
                if *color == ui.t.text {
                    ui.c.fill_round_rect(ui.x0, ui.y + ui.t.s(2.0), ui.t.s(3.0), lh - ui.t.s(4.0), ui.t.s(1.5) as f32, ui.t.accent);
                }
                let x = ui.x0 + ui.t.s(7.0);
                ui.clipped(left, x, ui.y, ui.w - vw - ui.t.s(15.0), f, *color);
                ui.c.draw_text(value, ui.x0 + ui.w - vw, ui.y, f, *color);
                ui.y += lh + ui.t.s(1.0);
                if let Some(a) = action {
                    ui.clickable(start, a.clone());
                }
            }
        });
    }

    /// A strip of small buttons ending at `right`, the chosen ones raised. Returns its left edge.
    fn segments(&mut self, right: i32, y: i32, h: i32, items: &[(String, bool, Action)]) -> i32 {
        let f = self.font(8.5, FW_SEMIBOLD);
        let (pad, edge) = (self.t.s(6.0), self.t.s(2.0));
        let widths: Vec<i32> = items.iter().map(|i| self.c.measure_text(&i.0, f).0 + pad * 2).collect();
        let total = widths.iter().sum::<i32>() + edge * (items.len() as i32 + 1);
        let left = right - total;
        self.c.fill_round_rect(left, y, total, h, self.t.s(4.0) as f32, self.t.text.alpha(0.07));
        let mut x = left + edge;
        for ((label, on, action), w) in items.iter().zip(widths) {
            let (bh, r) = (h - edge * 2, self.t.s(3.0) as f32);
            if *on {
                self.c.fill_round_rect(x, y + edge, w, bh, r, if self.t.light { Color::rgb(255, 255, 255) } else { Color::rgba(255, 255, 255, 38) });
                self.c.stroke_round_rect_r(x, y + edge, w, bh, r, self.t.text.alpha(0.13));
            } else if self.over(x, y, w, h) {
                self.c.fill_round_rect(x, y + edge, w, bh, r, self.t.text.alpha(0.05));
            }
            let (tw, th) = self.c.measure_text(label, f);
            self.c.draw_text(label, x + (w - tw) / 2, y + (h - th) / 2, f, if *on { self.t.text } else { self.t.dim });
            self.hits.push(Hit { x, y, w, h, action: action.clone() });
            x += w + edge;
        }
        left
    }

    /// A section title with strips of buttons on the right, the last one at the edge.
    fn section_with(&mut self, name: &str, strips: &[Vec<(String, bool, Action)>]) {
        self.space(8.0);
        let h = self.t.s(19.0);
        let mut x = self.x0 + self.w;
        for strip in strips.iter().rev() {
            x = self.segments(x, self.y, h, strip) - self.t.s(6.0);
        }
        let f = self.font(CAPTION_DIP, FW_SEMIBOLD);
        let th = self.c.measure_text(name, f).1;
        self.clipped(name, self.x0, self.y + (h - th) / 2, x - self.x0, f, self.t.text);
        self.y += h + self.t.s(4.0);
    }

    /// Process filters on the right, with optional GPU / VRAM sorting.
    fn proc_section_sorted(&mut self, name: &str, by_vram: Option<bool>) {
        let mut strips = Vec::new();
        if let Some(vram) = by_vram {
            strips.push(vec![("GPU".to_string(), !vram, Action::GpuSort(false)), ("VRAM".to_string(), vram, Action::GpuSort(true))]);
        }
        strips.push(vec![("SYS".to_string(), self.proc_filter.0, Action::ProcFilter(true)), ("USER".to_string(), self.proc_filter.1, Action::ProcFilter(false))]);
        self.section_with(name, &strips);
    }

    /// The parts of a whole as one rounded bar; hovering a part makes it brighter and names it
    /// with its size and share.
    fn stacked_bar(&mut self, slices: &[(String, u64, Color)]) {
        let total: u64 = slices.iter().map(|s| s.1).sum();
        if total == 0 {
            return;
        }
        let h = self.t.s(16.0);
        let y = self.y + self.t.s(2.0);
        let r = self.t.s(4.0) as f32;
        let font = self.font(CAPTION_DIP, FW_NORMAL);
        let (x0, w) = (self.x0, self.w);
        let gap = self.t.s(1.5).max(1);
        let mut x = x0;
        let mut sum = 0u64;
        let n = slices.len();
        for (i, (label, v, col)) in slices.iter().enumerate() {
            sum += *v;
            let end = x0 + if i + 1 == n { w } else { (w as f64 * sum as f64 / total as f64).round() as i32 };
            if end <= x {
                continue;
            }
            let hovered = self.over(x, y - self.t.s(3.0), end - x, h + self.t.s(6.0));
            // brighter: lighter and, for a see-through part, more solid
            let c = if hovered { lighten(*col).alpha(((col.a as f32 / 255.0) * 1.5 + 0.2).min(1.0)) } else { *col };
            self.c.fill_round_rect_cols(x0, y, w, h, r, x, if i + 1 == n { end } else { end - gap }, c);
            let pct = (*v as f64 / total as f64 * 100.0).round() as i32;
            self.tips.push(Tip { ax: None, x, y: y - self.t.s(3.0), w: end - x, h: h + self.t.s(6.0), font, text: format!("{label}: {} ({pct}%)", format_bytes(*v)) });
            x = end;
        }
        self.y = y + h + self.t.s(8.0);
    }

    fn section(&mut self, name: &str) {
        self.space(8.0);
        let f = self.font(CAPTION_DIP, FW_SEMIBOLD);
        let (_, h) = self.clipped(name, self.x0, self.y, self.w, f, self.t.text);
        self.y += h + self.t.s(4.0);
    }

    fn row(&mut self, label: &str, value: &str) {
        self.row_colored(label, value, self.t.text);
    }

    fn row_colored(&mut self, label: &str, value: &str, color: Color) {
        self.row_lv(label, value, self.t.dim, color);
    }

    /// A row of a popup with a "More" fold, drawn by `flush_fold`. Shown with the fold closed when
    /// it is on (`default_on`, flipped by a click on its label with the fold open).
    fn frow(&mut self, key: &'static str, default_on: bool, label: &str, value: &str, color: Color) {
        self.frow_x(key, default_on, label, value, color, Extra::None);
    }

    /// A fold row with a bar, tooltip, tag or link.
    fn frow_x(&mut self, key: &'static str, default_on: bool, label: &str, value: &str, color: Color, extra: Extra) {
        let on = default_on != self.flipped.contains(key);
        self.fold.push(FRow { key, on, label: label.to_string(), value: value.to_string(), color, extra });
    }

    /// Always keep the fold toggle accessible, even when every row is pinned open.
    fn fold_card(&mut self, fold: &str) {
        let open = self.expanded.contains(fold);
        self.fold_open = open;
        let folded = !self.fold.is_empty();
        self.card(|ui| {
            let start = ui.y;
            ui.flush_fold();
            if folded {
                if ui.y > start {
                    ui.divider();
                }
                ui.more_toggle(fold, open);
            }
        });
    }

    /// Expanded cards distinguish pinned rows from details that disappear on collapse.
    /// Clicking a label changes its pin, and dragging a row changes its position.
    fn flush_fold(&mut self) {
        let rows = std::mem::take(&mut self.fold);
        let keys: Vec<&str> = rows.iter().map(|r| r.key).collect();
        let place = arrange(&keys, self.order);
        let mut rows: Vec<Option<FRow>> = rows.into_iter().map(Some).collect();
        let dragged = self.drag.as_ref().map(|d| d.0.clone());
        let f = self.font(BODY_DIP, FW_NORMAL);
        let pad = self.t.s(3.0);
        for i in place {
            let Some(r) = rows[i].take() else { continue };
            if !self.fold_open && !r.on {
                continue;
            }
            let start = self.y;
            if let Extra::Bar(v) = r.extra {
                self.load_bar(v, r.key);
            }
            if self.fold_open {
                // the label is the switch: a faint box under the mouse
                let (lw, lh) = self.c.measure_text(&r.label, f);
                let lw = lw.min(self.w / 2) + pad;
                if dragged.is_none() && self.over(self.x0, start, lw, lh) {
                    self.c.fill_round_rect(self.x0 - pad, start, lw + pad, lh, pad as f32, self.t.text.alpha(0.06));
                }
                self.hits.push(Hit { x: self.x0, y: start, w: lw, h: lh, action: Action::ToggleRow(r.key.to_string()) });
            }
            let (label, value) = r.colors(self.t, self.fold_open);
            match &r.extra {
                Extra::Tag(tag, _) => self.tag_row(&r.label, Some(tag), &r.value, label, value),
                _ => self.row_lv(&r.label, &r.value, label, value),
            }
            match r.extra {
                Extra::None | Extra::Bar(_) => {}
                Extra::LabelTip(key) => {
                    let (w, h) = self.c.measure_text(&r.label, f);
                    self.tips_for_rect(self.x0 + self.indent, start, w.min(self.w), h, t(key));
                }
                Extra::Tip(text) => self.hover_tip(start, text),
                Extra::Tag(_, text) => {
                    if !text.is_empty() {
                        self.hover_tip(start, text);
                    }
                }
                Extra::Link(uri, text) => {
                    self.clickable(start, Action::OpenUri(uri.to_string()));
                    self.hover_tip(start, text);
                }
            }
            if dragged.as_deref() == Some(r.key) {
                self.c.fill_round_rect(self.x0 - pad, start, self.w + pad * 2, self.y - start, pad as f32, self.t.accent.alpha(0.18));
            }
            // rows sharing a key (one per fan) are one block
            match self.frows.last_mut() {
                Some(last) if last.key == r.key && last.y + last.h == start => last.h = self.y - start,
                _ => self.frows.push(FoldHit { key: r.key, x: 0, y: start, w: self.c.w, h: self.y - start }),
            }
        }
        if let Some((key, my)) = self.drag.clone() {
            if self.frows.iter().any(|r| r.key == key) {
                let (_, ly) = drop_slot(&self.frows, &key, my);
                let ly = ly - self.t.s(3.0);
                self.c.fill_round_rect(self.x0 - pad, ly - self.t.s(1.0), self.w + pad * 2, self.t.s(2.0).max(2), self.t.s(1.0) as f32, self.t.accent);
            }
        }
        self.fold_open = false;
    }

    /// The bar of a load row, in the row about to be drawn.
    fn load_bar(&mut self, v: f32, _key: &str) {
        let f = self.font(BODY_DIP, FW_NORMAL);
        let h = self.c.measure_text("X", f).1;
        let value_w = self.t.s(44.0);
        let x = self.x0 + (self.w as f32 * 0.53) as i32;
        let w = self.x0 + self.w - value_w - x;
        let bh = self.t.s(4.0);
        let y = self.y + (h - bh) / 2;
        self.c.fill_round_rect(x, y, w, bh, bh as f32 / 2.0, self.t.text.alpha(0.08));
        let fw = (w as f32 * v.clamp(0.0, 1.0)).round() as i32;
        if fw > 0 {
            let col = self.t.chart_color(self.kind, v);
            self.c.fill_round_rect(x, y, fw.max(bh), bh, bh as f32 / 2.0, col);
        }
    }

    /// Row with explicit label and value colours.
    fn row_lv(&mut self, label: &str, value: &str, label_color: Color, color: Color) {
        let f = self.font(BODY_DIP, FW_NORMAL);
        let (vw, mut h) = self.c.measure_text(value, f);
        if value.is_empty() {
            // label-only row: take the height from the label, an empty string measures 0
            h = self.c.measure_text(label, f).1;
        }
        // A short label can give its unused space to long values such as GPU memory.
        // If both sides are long, keep the same minimum space for the label.
        let available = (self.w - self.indent - self.t.s(8.0)).max(0);
        let limit = self.w * 2 / 3;
        let vw = if vw > limit {
            let label_w = self.c.measure_text(label, f).0;
            vw.min(limit.max(available - label_w))
        } else {
            vw
        };
        self.clipped(label, self.x0 + self.indent, self.y, (available - vw).max(0), f, label_color);
        self.clipped(value, self.x0 + self.w - vw, self.y, vw, f, color);
        self.y += h + self.t.s(ROW_GAP_DIP);
    }

    /// Process row: name, an optional small dim tag in front of the value, the value.
    fn proc_row(&mut self, label: &str, tag: Option<&str>, value: &str) {
        self.tag_row(label, tag, value, self.t.text, self.t.text)
    }

    /// Two right-aligned columns. Measure the actual rates so a wide number borrows
    /// space from the name, which has a full-text tooltip when clipped.
    fn net_proc_row(&mut self, name: &str, tag: Option<&str>, current: Option<&ProcInfo>) {
        let rates = net_proc_rates(current, self.t.net_bits, self.t.net_upload_first);
        let rate_font = self.font(CAPTION_DIP, FW_NORMAL);
        let name_font = self.font(BODY_DIP, FW_NORMAL);
        let tag_font = self.font(9.0, FW_NORMAL);
        let height = self.c.measure_text("X", name_font).1;
        let gap = self.t.s(6.0);
        let tag_w = tag.map_or(0, |text| self.c.measure_text(text, tag_font).0 + gap);
        let room = (self.w - self.indent - tag_w - 2 * gap).max(0);
        let [a, b] = rates.each_ref().map(|s| self.c.measure_text(s, rate_font));
        let col_w = self.t.s(70.0).max(a.0).max(b.0).min(room / 2);
        let name_w = room - 2 * col_w;
        let left = self.x0 + self.indent;
        self.clipped(name, left, self.y, name_w, name_font, self.t.text);
        if let Some(tag) = tag {
            let th = self.c.measure_text(tag, tag_font).1;
            self.c.draw_text(tag, left + name_w + gap, self.y + (height - th) / 2, tag_font, self.t.dim.alpha(0.8));
        }
        let right = self.x0 + self.w;
        for ((text, (w, h)), edge) in rates.iter().zip([a, b]).zip([right - col_w - gap, right]) {
            let w = w.min(col_w);
            self.clipped(text, edge - w, self.y + (height - h) / 2, w, rate_font, self.t.text);
        }
    }

    /// `row` with a small dim tag in front of the value.
    fn tag_row(&mut self, label: &str, tag: Option<&str>, value: &str, label_color: Color, color: Color) {
        let f = self.font(BODY_DIP, FW_NORMAL);
        let (vw, h) = self.c.measure_text(value, f);
        let mut right = self.w - vw - self.t.s(8.0);
        if let Some(tag) = tag {
            let ft = self.font(9.0, FW_NORMAL);
            let (tw, th) = self.c.measure_text(tag, ft);
            right -= tw;
            self.c.draw_text(tag, self.x0 + right, self.y + (h - th) / 2, ft, self.t.dim.alpha(0.8));
            right -= self.t.s(6.0);
        }
        self.clipped(label, self.x0 + self.indent, self.y, right - self.indent, f, label_color);
        self.c.draw_text(value, self.x0 + self.w - vw, self.y, f, color);
        self.y += h + self.t.s(ROW_GAP_DIP);
    }

    /// Dim line of segments joined with `sep`; a segment with a copy text is a click-to-copy
    /// target with its own hit and a "Copy" tooltip.
    fn info_row(&mut self, segs: &[(String, Option<String>)], sep: &str, color: Color) {
        let f = self.font(BODY_DIP, FW_NORMAL);
        let h = self.c.measure_text("X", f).1;
        // flush left, right under the interface name
        let mut x = self.x0;
        let edge = self.x0 + self.w;
        let ft = self.font(CAPTION_DIP, FW_NORMAL);
        for (i, (text, copy)) in segs.iter().enumerate() {
            if i > 0 {
                let (w, _) = self.c.draw_text(sep, x, self.y, f, color);
                x += w;
            }
            let flash = match (&self.copied, copy) {
                (Some((ct, p)), Some(c)) if ct == c => Some(*p),
                _ => None,
            };
            let mut col = color;
            if let Some(p) = flash {
                // accent glow behind the text that fades out
                let (tw, _) = self.c.measure_text(text, f);
                let pad = self.t.s(3.0);
                self.c.fill_round_rect(x - pad, self.y, tw + pad * 2, h, pad as f32, self.t.accent.alpha(0.4 * (1.0 - p)));
                col = self.t.text;
            }
            let (w, _) = self.c.draw_text_clipped(text, x, self.y, (edge - x).max(1), f, col);
            if let Some(c) = copy {
                self.hits.push(Hit { x, y: self.y, w, h, action: Action::Copy(c.clone()) });
                let tip = if flash.is_some() { t("popup.copied") } else { t("popup.copy") };
                self.tips.push(Tip { ax: None, x, y: self.y, w, h, font: ft, text: tip });
            }
            x += w;
            if x >= edge {
                break;
            }
        }
        self.y += h + self.t.s(ROW_GAP_DIP);
    }

    /// Dim text word-wrapped to the popup width, indented like a sub-row.
    fn wrapped(&mut self, text: &str, color: Color) {
        let f = self.font(10.0, FW_NORMAL);
        let x0 = self.x0 + self.t.s(12.0);
        let max_w = self.w - self.t.s(12.0);
        let h = self.c.measure_text("X", f).1;
        let mut line = String::new();
        for word in text.split(' ') {
            let candidate = if line.is_empty() { word.to_string() } else { format!("{line} {word}") };
            if line.is_empty() || self.c.measure_text(&candidate, f).0 <= max_w {
                line = candidate;
            } else {
                self.c.draw_text(&line, x0, self.y, f, color);
                self.y += h + self.t.s(1.0);
                line = word.to_string();
            }
        }
        if !line.is_empty() {
            self.c.draw_text(&line, x0, self.y, f, color);
            self.y += h + self.t.s(1.0);
        }
        self.space(3.0);
    }

    /// The "More" / "Less" line (with a chevron) at the foot of a card whose rarely needed rows
    /// fold away; `key` is the expand key (kept in the config, so the choice survives).
    fn more_toggle(&mut self, key: &str, open: bool) {
        let f = self.font(CAPTION_DIP, FW_NORMAL);
        let text = if open { t("popup.less") } else { t("popup.more") };
        let start = self.y;
        let (_, h) = self.c.draw_text(&text, self.x0, self.y, f, self.t.text);
        self.chevron(self.x0 + self.w - self.t.s(12.0), self.y + h / 2, open, self.t.dim);
        self.y += h + self.t.s(ROW_GAP_DIP);
        self.clickable(start, Action::Expand(key.to_string()));
    }

    /// A drawn chevron (the font's triangles are too small), its left end at `x`.
    fn chevron(&mut self, x: i32, cy: i32, up: bool, color: Color) {
        let (cw, ch) = (self.t.s(8.0) as f32, self.t.s(4.0) as f32);
        let (x, cy) = (x as f32, cy as f32 + 1.0);
        let (top, tip) = if up { (cy + ch / 2.0, cy - ch / 2.0) } else { (cy - ch / 2.0, cy + ch / 2.0) };
        let width = self.t.s(1.2) as f32;
        self.c.draw_line(x, top, x + cw / 2.0, tip, width, color);
        self.c.draw_line(x + cw / 2.0, tip, x + cw, top, width, color);
    }

    /// Hovering the rows drawn since `from_y` shows `text` as a tooltip.
    fn hover_tip(&mut self, from_y: i32, text: String) {
        let font = self.font(CAPTION_DIP, FW_NORMAL);
        self.tips.push(Tip { ax: None, x: self.x0, y: from_y, w: self.w, h: self.y - from_y, font, text });
    }

    /// Make the rows drawn since `from_y` react to a click.
    /// A tooltip for any content rect.
    fn tips_for_rect(&mut self, x: i32, y: i32, w: i32, h: i32, text: String) {
        let font = self.font(CAPTION_DIP, FW_NORMAL);
        self.tips.push(Tip { ax: None, x, y, w, h, font, text });
    }

    fn clickable(&mut self, from_y: i32, action: Action) {
        self.hits.push(Hit { x: self.x0, y: from_y, w: self.w, h: self.y - from_y, action });
    }

    /// A device toggle covers the card but never the gap before the next device.
    fn clickable_card(&mut self, from_y: i32, action: Action) {
        let h = self.y - from_y - self.t.s(CARD_GAP_DIP);
        self.hits.push(Hit { x: self.x0, y: from_y, w: self.w, h, action });
    }

    /// Text colour for a row that can be switched off: full when on, faded when off.
    fn on_off(&self, base: Color, on: bool) -> Color {
        if on {
            base
        } else {
            base.alpha(0.45)
        }
    }

    /// Label and value with a thin bar across the card under them.
    fn bar_row(&mut self, label: &str, frac: f32, value: &str, color: Color) {
        let f = self.font(10.5, FW_NORMAL);
        let (vw, h) = self.c.measure_text(value, f);
        self.clipped(label, self.x0 + self.indent, self.y, self.w - self.indent - vw - self.t.s(8.0), f, self.t.text);
        self.c.draw_text(value, self.x0 + self.w - vw, self.y, f, self.t.dim);
        self.y += h + self.t.s(3.0);
        let bh = self.t.s(4.0);
        self.c.fill_round_rect(self.x0, self.y, self.w, bh, bh as f32 / 2.0, self.t.text.alpha(0.08));
        let fw = (self.w as f32 * frac.clamp(0.0, 1.0)).round() as i32;
        if fw > 0 {
            self.c.fill_round_rect(self.x0, self.y, fw.max(bh), bh, bh as f32 / 2.0, color);
        }
        self.y += bh + self.t.s(4.0);
    }

    /// The basic history plots keep the strip's style and live hover values.
    fn chart_box(&mut self, h_dip: f32) -> (i32, i32, i32, i32) {
        self.chart_box_px(self.t.s(h_dip))
    }

    fn chart_box_px(&mut self, h: i32) -> (i32, i32, i32, i32) {
        let edge = self.inset;
        let (x0, w) = (self.x0 - edge, self.w + edge * 2);
        if edge == 0 {
            let (fill, stroke) = self.t.style.card(self.t.light);
            let r = self.t.s(4.0) as f32;
            self.c.fill_round_rect(x0, self.y, w, h, r, fill);
            self.c.stroke_round_rect_r(x0, self.y, w, h, r, stroke.unwrap_or(self.t.dim.alpha(0.2)));
        }
        let rect = (x0 + 1, self.y + 1, (w - 2).max(1), (h - 2).max(1));
        for i in 1..4 {
            self.c.fill_rect(rect.0, rect.1 + rect.3 * i / 4, rect.2, 1, self.t.text.alpha(0.06));
        }
        self.y += h + if edge == 0 { self.t.s(6.0) } else { 0 };
        self.last_chart = rect;
        rect
    }

    /// Single 0..1 series.
    fn chart(&mut self, values: &[f32], h_dip: f32, color: Color) {
        let (x, y, w, h) = self.chart_box(h_dip);
        let lw = self.t.s(1.5) as f32;
        self.c.area_chart(x, y, w, h, values, color, self.t.style.chart_fill(), lw);
    }

    /// The values of the chart drawn last at the mouse: a dot where each of its `lines` (0..1, as
    /// drawn, in its colour) crosses the mouse's column and a box with `text`, which gets the
    /// index of that moment in a series of a given length (None when that series has none there).
    fn probe(&mut self, lines: &[(&[f32], Color)], text: impl Fn(&dyn Fn(usize) -> Option<usize>) -> String) {
        let (x, y, w, h) = self.last_chart;
        self.charts.push((x, y, w, h));
        let Some((mx, my)) = self.mouse else { return };
        if mx < x || mx >= x + w || my < y || my >= y + h {
            return;
        }
        let dx = mx - x;
        let label = text(&|n| series_index(n, w, dx));
        if label.is_empty() {
            return;
        }
        // how long ago that moment was, from the longest of the lines: "−01:22 · Load: 34%"
        let n = lines.iter().map(|l| l.0.len()).max().unwrap_or(0);
        let label = match series_index(n, w, dx) {
            Some(i) => format!("\u{2212}{} \u{00B7} {label}", ago(self.ages.0 + (n - 1 - i) as f32 * self.ages.1)),
            None => label,
        };
        self.c.fill_rect(mx, y, 1, h, self.t.text.alpha(0.3));
        let (r, ring) = (self.t.s(1.5) as f32, self.t.s(0.6) as f32);
        for (values, color) in lines {
            let Some(i) = series_index(values.len(), w, dx) else { continue };
            let cy = (y + h) as f32 - values[i].clamp(0.0, 1.0) * h as f32;
            let cx = mx as f32 + 0.5;
            // a ring in the text colour keeps the dot visible on its own fill
            self.c.fill_circle(cx, cy, r + ring, self.t.text.alpha(0.85));
            self.c.fill_circle(cx, cy, r, *color);
        }
        let font = self.font(CAPTION_DIP, FW_NORMAL);
        self.tips.push(Tip { ax: Some(mx), x, y, w, h, font, text: label });
    }

    /// A 0..1 series filled, and a second 0..1 one over it as a bare line in its own colour
    /// (GPU load and the video memory in use).
    fn chart_with_line(&mut self, values: &[f32], line: &[f32], h_dip: f32, color: Color, line_color: Color) {
        let (x, y, w, h) = self.chart_box(h_dip);
        self.c.line_chart(x, y, w, h, values, color, color.alpha(0.3));
        if !line.is_empty() {
            self.c.line_chart(x, y, w, h, line, line_color, line_color.alpha(0.0));
        }
    }

    /// Two values side by side over a graph, each with the colour of its line; a click on one
    /// with an action switches its line.
    fn two_values(&mut self, items: [(&str, &str, Color, bool, Option<Action>); 2]) {
        let (f, fb) = (self.font(CAPTION_DIP, FW_NORMAL), self.font(TITLE_DIP, FW_SEMIBOLD));
        let half = self.w / 2;
        let (top, r) = (self.y, self.t.s(4.0));
        let mut h = 0;
        for (i, (label, value, color, on, action)) in items.into_iter().enumerate() {
            let x = self.x0 + half * i as i32;
            let lh = self.c.measure_text(label, f).1;
            self.c.fill_circle((x + r) as f32, top as f32 + lh as f32 / 2.0, r as f32, self.on_off(color, on));
            self.clipped(label, x + self.t.s(14.0), top, half - self.t.s(18.0), f, self.on_off(self.t.dim, on));
            let (_, vh) = self.clipped(value, x, top + lh, half - self.t.s(4.0), fb, self.on_off(self.t.text, on));
            h = lh + vh;
            if let Some(action) = action {
                self.hits.push(Hit { x, y: top, w: half, h, action });
            }
        }
        self.y = top + h + self.t.s(4.0);
    }

    /// One shared vertical scale for both byte rates. Keep the colour, click action
    /// and history together when reversing the network display order.
    fn rates(&mut self, m: &MetricsData, network: bool) {
        let (history, floor) = if network {
            (self.history.map_or(&m.net_history, |h| &h.net), 10.0 * 1024.0)
        } else {
            (self.history.map_or(&m.disk_history, |h| &h.disk), 1024.0 * 1024.0)
        };
        let (a, b): (Vec<_>, Vec<_>) = history.iter().copied().unzip();
        let mut rows = if network {
            [
                (format!("↓ {}", t("popup.download")), m.net_rx, a, DOWN, self.t.net_rx, Some(Action::ToggleNetSeries(true))),
                (format!("↑ {}", t("popup.upload")), m.net_tx, b, UP, self.t.net_tx, Some(Action::ToggleNetSeries(false))),
            ]
        } else {
            [
                (t("popup.read"), m.disk_read, a, READ, true, None),
                (t("popup.write"), m.disk_write, b, WRITE, true, None),
            ]
        };
        if network && self.t.net_upload_first {
            rows.swap(0, 1);
        }
        let [(first, lhs, mut a, ca, show_a, x), (second, rhs, mut b, cb, show_b, y)] = rows;
        if !show_a {
            a.clear();
        }
        if !show_b {
            b.clear();
        }
        let max = a.iter().chain(&b).copied().fold(floor, f32::max);
        let bits = self.t.net_bits;
        let rate = |v| if network { format_net_rate(v, bits) } else { format_bytes_rate(v) };
        self.card_to(true, |ui| {
            ui.two_values([(&first, &rate(lhs), ca, show_a, x), (&second, &rate(rhs), cb, show_b, y)]);
            // Share the original 70 DIP between the scale and the plot. Grid lines,
            // series and hover tracking all use the same rectangle below the caption.
            let note = tf("popup.scale", &[("rate", &rate(max as f64))]);
            let font = ui.font(CAPTION_DIP, FW_NORMAL);
            let (_, text_h) = ui.clipped(&note, ui.x0, ui.y, ui.w, font, ui.t.dim);
            let caption_h = text_h + ui.t.s(3.0);
            ui.y += caption_h;
            let (x, y, w, h) = ui.chart_box_px(ui.t.s(70.0) - caption_h);
            let fill = ui.t.style.chart_fill() * 0.8;
            let lw = ui.t.s(1.5) as f32;
            for (values, color) in [(&mut a, ca), (&mut b, cb)] {
                for v in values.iter_mut() {
                    *v /= max;
                }
                ui.c.area_chart(x, y, w, h, values, color, fill, lw);
            }
            ui.probe(&[(&a, ca), (&b, cb)], |at| {
                let mut parts = Vec::new();
                for (name, values) in [(&first, &a), (&second, &b)] {
                    if let Some(i) = at(values.len()) {
                        parts.push(format!("{name}: {}", rate((values[i] * max) as f64)));
                    }
                }
                parts.join(" · ")
            });
        });
    }

    /// Per-core bars. The two threads of an SMT core sit close together with the virtual one
    /// drawn lighter; hovering a bar names the core and shows its load.
    fn cores(&mut self, cores: &[f32], classes: &[u8], breaks_at: &[bool], smt: &[bool], ids: &[u16]) {
        let n = cores.len().max(1) as i32;
        let (x, y, w, h) = self.chart_box(56.0);
        let pad = self.t.s(4.0);
        let has_smt = smt.iter().any(|s| *s);
        let gap_core = if n > 48 { 1 } else if has_smt { self.t.s(4.0) } else { self.t.s(2.0) };
        let gap_thread = self.t.s(1.0);
        let gap_at = |i: usize| -> i32 {
            if i == 0 {
                0
            } else if smt.get(i).copied().unwrap_or(false) {
                gap_thread
            } else {
                gap_core
            }
        };
        let gaps: i32 = (0..cores.len()).map(gap_at).sum();
        let breaks = if self.t.split_pe { breaks_at.iter().filter(|b| **b).count() as i32 } else { 0 };
        let extra = self.t.s(4.0);
        let per_break = 2 * extra + 1 + gap_core;
        let bw = ((w - pad * 2 - gaps - breaks * per_break) / n).max(1);
        let total = bw * n + gaps + breaks * per_break;
        let mut bx = x + (w - total) / 2;
        let max_h = (h - pad * 2) as f32;
        let top = classes.iter().copied().max().unwrap_or(0);
        let hybrid = classes.iter().any(|c| *c != top);
        let f = self.font(CAPTION_DIP, FW_NORMAL);
        for (i, v) in cores.iter().enumerate() {
            let class = classes.get(i).copied().unwrap_or(top);
            let is_smt = smt.get(i).copied().unwrap_or(false);
            bx += gap_at(i);
            if self.t.split_pe && breaks_at.get(i).copied().unwrap_or(false) {
                bx += extra;
                self.c.fill_rect(bx, y + pad, 1, max_h as i32, self.t.dim.alpha(0.35));
                bx += 1 + extra + gap_core;
            }
            let mut col = self.t.chart_color(Kind::Cpu, *v);
            if class != top {
                col = col.alpha(0.6);
            }
            if is_smt {
                col = col.alpha(0.55);
            }
            self.c.fill_rect(bx, y + pad, bw, max_h as i32, self.t.dim.alpha(0.1));
            self.c.fill_bar(bx, y + h - pad, bw, (v * max_h).max(1.0), col);
            let id = ids.get(i).map(|d| d.to_string()).unwrap_or_else(|| i.to_string());
            let mut name = tf("popup.cpu_n", &[("n", &id)]);
            let mut tags: Vec<&str> = Vec::new();
            if hybrid {
                tags.push(if class == top { "P" } else { "E" });
            }
            if is_smt {
                tags.push("SMT");
            }
            if !tags.is_empty() {
                name = format!("{name} ({})", tags.join(", "));
            }
            self.tips.push(Tip { ax: None, x: bx, y: y + pad, w: bw, h: max_h as i32, font: f, text: format!("{name}: {}", pct(*v)) });
            bx += bw;
        }
    }

    /// Pie chart on the left, colour legend with values on the right. The hovered slice is
    /// drawn lighter and slightly larger, its legend row in the text colour.
    fn pie(&mut self, slices: &[(String, u64, Color)]) {
        let total: u64 = slices.iter().map(|s| s.1).sum();
        if total == 0 {
            return;
        }
        let d = self.t.s(84.0);
        let r = d as f32 / 2.0;
        let cx = self.x0 as f32 + r + self.t.s(2.0) as f32;
        let cy = self.y as f32 + r + self.t.s(2.0) as f32;
        let tau = std::f32::consts::TAU;
        let mut a = 0.0f32;
        let mut geom = PieGeom { cx, cy, r, slices: Vec::new() };
        for (i, (_, v, col)) in slices.iter().enumerate() {
            let span = tau * (*v as f32 / total as f32);
            let end = if i + 1 == slices.len() { tau } else { a + span };
            let hovered = self.hover == Some(i);
            let (rr, c) = if hovered { (r + self.t.s(3.0) as f32, lighten(*col)) } else { (r, *col) };
            if end > a {
                self.c.fill_pie(cx, cy, rr, a, end, c);
            }
            geom.slices.push((a, end));
            a = end;
        }
        // thin separators between slices
        for (s, _) in geom.slices.iter().skip(1) {
            let ex = cx + s.sin() * r;
            let ey = cy - s.cos() * r;
            let steps = (r as i32).max(1);
            for k in 0..=steps {
                let f = k as f32 / steps as f32;
                self.c.fill_rect((cx + (ex - cx) * f) as i32, (cy + (ey - cy) * f) as i32, 1, 1, self.t.dim.alpha(0.25));
            }
        }
        // legend
        let lf = self.font(10.0, FW_NORMAL);
        let lx = self.x0 + d + self.t.s(16.0);
        let sw = self.t.s(8.0);
        // centred on the pie
        let rows_h: i32 = slices.iter().map(|(label, ..)| self.c.measure_text(label, lf).1 + self.t.s(4.0)).sum::<i32>() - self.t.s(4.0);
        let mut ly = self.y + self.t.s(2.0) + ((d - rows_h) / 2).max(0);
        for (i, (label, v, col)) in slices.iter().enumerate() {
            let (_, th) = self.c.measure_text(label, lf);
            self.c.fill_round_rect(lx, ly + (th - sw) / 2, sw, sw, 2.0, *col);
            let pct = (*v as f64 / total as f64 * 100.0).round() as i32;
            let value = format!("{} ({pct}%)", format_bytes(*v));
            let (vw, _) = self.c.measure_text(&value, lf);
            let colour = if self.hover == Some(i) { self.t.text } else { self.t.dim };
            self.clipped(label, lx + sw + self.t.s(6.0), ly, self.x0 + self.w - lx - sw - self.t.s(6.0) - vw - self.t.s(6.0), lf, colour);
            self.c.draw_text(&value, self.x0 + self.w - vw, ly, lf, self.t.text);
            ly += th + self.t.s(4.0);
        }
        self.y = (self.y + d + self.t.s(6.0)).max(ly + self.t.s(2.0));
        self.pie = Some(geom);
    }

    fn breakdown_section(&mut self, name: &str) {
        self.space(8.0);
        let f = self.font(CAPTION_DIP, FW_SEMIBOLD);
        let (_, h) = self.c.draw_text(name, self.x0, self.y, f, self.t.text);
        let bh = h + self.t.s(2.0);
        let bw = bh + self.t.s(6.0);
        let by = self.y - self.t.s(1.0);
        let r = self.t.s(2.5) as f32;
        let mut x = self.x0 + self.w;
        for bar in [true, false] {
            x -= bw;
            let on = self.mem_bar == bar;
            if on {
                self.c.fill_round_rect(x, by, bw, bh, r, self.t.text.alpha(0.16));
            } else {
                self.c.stroke_round_rect_r(x, by, bw, bh, r, self.t.dim.alpha(0.5));
            }
            let col = if on { self.t.text } else { self.t.dim.alpha(0.7) };
            let (cx, cy) = (x as f32 + bw as f32 / 2.0, by as f32 + bh as f32 / 2.0);
            if bar {
                let (iw, ih) = (self.t.s(11.0), self.t.s(4.0));
                self.c.fill_round_rect(cx as i32 - iw / 2, cy as i32 - ih / 2, iw, ih, ih as f32 / 2.0, col);
            } else {
                self.c.fill_circle(cx, cy, self.t.s(4.0) as f32, col);
            }
            self.hits.push(Hit { x, y: by, w: bw, h: bh, action: Action::MemBar(bar) });
            x -= self.t.s(4.0);
        }
        self.y += h + self.t.s(6.0);
    }

    /// Small dots with their labels in a row, wrapped to the width.
    fn legend(&mut self, items: &[(&str, Color)]) {
        let f = self.font(CAPTION_DIP, FW_NORMAL);
        let mut x = self.x0;
        let r = self.t.s(4.0) as f32;
        let mut h = 0;
        for (label, col) in items {
            let (tw, th) = self.c.measure_text(label, f);
            let lead = if col.a > 0 { self.t.s(14.0) } else { 0 };
            if x > self.x0 && x + lead + tw > self.x0 + self.w {
                x = self.x0;
                self.y += h + self.t.s(3.0);
            }
            h = th;
            if col.a > 0 {
                self.c.fill_circle(x as f32 + r, self.y as f32 + th as f32 / 2.0, r, *col);
            }
            x += lead;
            self.clipped(label, x, self.y, (self.x0 + self.w - x).max(1), f, self.t.dim);
            x += tw + self.t.s(14.0);
        }
        self.y += h + self.t.s(4.0);
    }

    /// Reserve `n` process rows, each with a pinnable icon and a kill button when pinned.
    fn processes(&mut self, list: &[crate::metrics::processes::ProcInfo], mode: ProcMode, n: usize) {
        let text_h = self.c.measure_text("X", self.font(BODY_DIP, FW_NORMAL)).1;
        let icon = self.t.s(16.0);
        let gap = self.t.s(ROW_GAP_DIP).max(icon + self.t.s(7.0) - text_h);
        let row_h = text_h + gap;
        // Process lists are the final section. An empty list omits the last icon gap.
        let tail = if list.is_empty() && self.locks.is_empty() { gap - self.t.s(ROW_GAP_DIP) } else { 0 };
        let n = process_row_count(n, self.available_h - self.y + tail, row_h, self.t.s(22.0));
        let (x0, side) = (self.x0, self.t.s(8.0));
        // while the mouse is over the list its rows stay where they are (values still update)
        let list_top = self.y - gap / 2;
        let over_list = self.mouse.is_some_and(|(mx, my)| mx >= x0 && mx < x0 + self.w && my >= list_top && my < list_top + row_h * n as i32);
        self.locks.retain(|l| !reused_pid(&l.snap, list));
        let previous = self.frozen.take();
        let shown = over_list.then(|| {
            let Some(mut rows) = previous else { return list.to_vec() };
            rows.retain(|p| !reused_pid(p, list));
            for p in &mut rows {
                if let Some(q) = list.iter().find(|q| q.identity() == p.identity()) {
                    p.clone_from(q);
                }
            }
            rows
        });
        let latest = list;
        let list = shown.as_deref().unwrap_or(list);
        let pinned: Vec<_> = self.locks.iter().filter(|l| l.row < n).map(|l| l.snap.identity()).collect();
        let alive: Vec<_> = list.iter().map(|p| p.identity()).chain(pinned.iter().copied()).collect();
        self.icons.retain_instances(&alive);
        if list.is_empty() && self.locks.is_empty() {
            let f = self.font(10.5, FW_NORMAL);
            let text = t(match mode {
                ProcMode::Io => "popup.nothing_io",
                ProcMode::Net => "popup.nothing_net",
                _ => "popup.collecting",
            });
            self.clipped(&text, x0, self.y, self.w, f, self.t.dim);
            self.y += row_h * n as i32 - (gap - self.t.s(ROW_GAP_DIP));
            return;
        }
        let mut rest = list.iter().filter(|p| !pinned.contains(&p.identity()));
        for row in 0..n {
            let lock = self.locks.iter().position(|l| l.row == row);
            let p = match lock {
                Some(li) => {
                    // fresh values while the process is still listed, else the last known ones
                    if let Some(p) = list.iter().find(|p| p.identity() == self.locks[li].snap.identity()) {
                        self.locks[li].snap = p.clone();
                    }
                    self.locks[li].snap.clone()
                }
                None => match rest.next() {
                    Some(p) => p.clone(),
                    None => {
                        self.y += row_h;
                        continue;
                    }
                },
            };
            let top = self.y - gap / 2;
            let locked = lock.is_some();
            let hovered = self.mouse.is_some_and(|(mx, my)| mx >= x0 && mx < x0 + self.w && my >= top && my < top + row_h);
            if locked || hovered {
                let bg = self.t.text.alpha(if locked { 0.10 } else { 0.05 });
                self.c.fill_round_rect(x0 - side, top, self.w + side * 2, row_h, self.t.s(4.0) as f32, bg);
            }
            // Sample rows have no backing process. Never query real process handles for them.
            if icon > 0 && p.pid != 0 {
                let iy = self.y + (text_h - icon) / 2;
                let box_w = icon;
                if locked && p.create_time > 0 && self.icons.can_kill(p.identity()) {
                    // kill button in place of the icon
                    let over = self.mouse.is_some_and(|(mx, my)| mx >= x0 && mx < x0 + box_w && my >= iy && my < iy + icon);
                    let col = if over { Color::rgb(0xE5, 0x48, 0x48) } else { self.t.text.alpha(0.75) };
                    let (cx, cy) = ((x0 + icon / 2) as f32, (iy + icon / 2) as f32);
                    let r = icon as f32 * 0.24;
                    let lw = (self.t.scale * 1.5).max(1.0);
                    self.c.draw_line(cx - r, cy - r, cx + r, cy + r, lw, col);
                    self.c.draw_line(cx - r, cy + r, cx + r, cy - r, lw, col);
                    let f = self.font(CAPTION_DIP, FW_NORMAL);
                    self.tips.push(Tip { ax: None, x: x0, y: iy, w: box_w, h: icon, font: f, text: t("popup.kill_process") });
                    self.hits.push(Hit { x: x0, y: iy, w: box_w, h: icon, action: Action::KillProc(p.pid, p.create_time) });
                } else if let Some(img) = self.icons.get(p.identity(), icon) {
                    self.c.draw_image(&img.px, img.w, img.h, x0, iy, icon, icon);
                }
                self.indent = box_w + self.t.s(12.0);
            }
            let tag = if p.pid != 0 && self.icons.is_32bit(p.identity()) { Some(t("popup.bits32")) } else { None };
            match mode {
                ProcMode::Net => {
                    // A pinned or hovered row may have dropped out of the newest
                    // sample. Keep its position without reporting old rates as live.
                    let current = if locked || over_list {
                        latest.iter().find(|q| q.identity() == p.identity())
                    } else {
                        Some(&p)
                    };
                    self.net_proc_row(&p.name, tag.as_deref(), current);
                }
                ProcMode::Cpu => self.proc_row(&p.name, tag.as_deref(), &format!("{:.1}%", p.cpu * 100.0)),
                ProcMode::Mem => self.proc_row(&p.name, tag.as_deref(), &format_bytes(p.mem)),
                ProcMode::Io => self.proc_row(&p.name, tag.as_deref(), &format_bytes_rate(p.io)),
                ProcMode::Gpu if p.vram > 0 => self.proc_row(&p.name, tag.as_deref(), &format!("{} · {}", pct(p.gpu), format_bytes(p.vram))),
                ProcMode::Gpu => self.proc_row(&p.name, tag.as_deref(), &pct(p.gpu)),
            }
            // proc_row steps by the text height alone; rows here are taller to fit the icons
            self.y = top + gap / 2 + row_h;
            self.indent = 0;
            if p.pid != 0 {
                self.hits.push(Hit { x: x0, y: top, w: self.w, h: row_h, action: Action::LockProc(row, p) });
            }
        }
        *self.frozen = shown;
    }
}

#[derive(Clone, Copy, PartialEq)]
enum ProcMode {
    Cpu,
    Mem,
    Io,
    Net,
    /// GPU load and GPU memory
    Gpu,
}

fn net_proc_rates(current: Option<&ProcInfo>, bits: bool, upload_first: bool) -> [String; 2] {
    let rate = |bps| {
        let mut text = format_net_rate(bps, bits);
        text.retain(|c| c != ' ');
        text
    };
    let mut values = match current {
        Some(p) => [format!("↑ {}", rate(p.net_tx)), format!("↓ {}", rate(p.net_rx))],
        None => ["↑ —".into(), "↓ —".into()],
    };
    if !upload_first {
        values.swap(0, 1);
    }
    values
}

fn lighten(c: Color) -> Color {
    Color::rgba(
        c.r as u16 as u8 + ((255 - c.r as u16) * 3 / 10) as u8,
        c.g as u16 as u8 + ((255 - c.g as u16) * 3 / 10) as u8,
        c.b as u16 as u8 + ((255 - c.b as u16) * 3 / 10) as u8,
        c.a,
    )
}

/// "1 Gbit/s", "2.5 Gbit/s", "100 Mbit/s"
fn link_speed(bps: u64) -> String {
    let g = bps as f64 / 1e9;
    if g >= 1.0 {
        if (g - g.round()).abs() < 0.05 {
            format!("{} {}{}", g.round(), unit("gbit"), unit("per_s"))
        } else {
            format!("{g:.1} {}{}", unit("gbit"), unit("per_s"))
        }
    } else if bps >= 1_000_000 {
        format!("{} {}{}", bps / 1_000_000, unit("mbit"), unit("per_s"))
    } else {
        format!("{} kbit/s", bps / 1000)
    }
}

/// Convert Celsius readings to the selected display unit.
fn fmt_temp(c: f32, fahrenheit: bool) -> String {
    if fahrenheit {
        format!("{:.0} \u{00B0}F", c * 9.0 / 5.0 + 32.0)
    } else {
        format!("{c:.0} \u{00B0}C")
    }
}

/// A temperature difference (a guidance range, not a reading) in the configured unit.
/// Differences scale by 9/5 and must not take the +32 offset.
fn fmt_delta(lo: f32, hi: f32, fahrenheit: bool) -> String {
    if fahrenheit {
        format!("{:.0}-{:.0} \u{00B0}F", lo * 9.0 / 5.0, hi * 9.0 / 5.0)
    } else {
        format!("{lo:.0}-{hi:.0} \u{00B0}C")
    }
}

fn pct(v: f32) -> String {
    format!("{}%", (v * 100.0).round() as i32)
}

// ---------------------------------------------------------------- modules

/// "3.9 GHz" or "800 MHz".
fn clock_text(mhz: u32) -> String {
    if mhz >= 1000 {
        format!("{:.1} {}", mhz as f64 / 1000.0, unit("ghz"))
    } else {
        format!("{mhz} {}", unit("mhz"))
    }
}

/// "12 345" with thin grouping, for counts and rates.
fn grouped(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push('\u{2009}');
        }
        out.push(c);
    }
    out
}

/// "3 d 04:12" / "04:12" (hours:minutes).
fn uptime_text(secs: u64) -> String {
    let (d, h, m) = (secs / 86400, secs % 86400 / 3600, secs % 3600 / 60);
    if d > 0 {
        format!("{} {h:02}:{m:02}", tf("popup.days", &[("n", &d.to_string())]))
    } else {
        format!("{h:02}:{m:02}")
    }
}

/// "31% · 3.9 GHz" when the clock is known.
fn with_clock(value: String, mhz: Option<u32>) -> String {
    match mhz {
        Some(m) => format!("{value} · {}", clock_text(m)),
        None => value,
    }
}

/// Draw a module's popup.
fn draw_kind(ui: &mut Ui, kind: Kind, m: &MetricsData) {
    ui.kind = kind;
    match kind {
        Kind::Cpu => draw_cpu(ui, m),
        Kind::Mem => draw_mem(ui, m),
        Kind::Gpu => draw_gpu(ui, m),
        Kind::Npu => draw_npu(ui, m),
        Kind::Net => draw_net(ui, m),
        Kind::Disk => draw_disk(ui, m),
        Kind::Battery => battery_view::draw(ui, m),
    }
}

/// Borrow consecutive history directly. A wrapped ring needs one contiguous buffer.
fn history_slice(h: &VecDeque<f32>) -> std::borrow::Cow<'_, [f32]> {
    let (a, b) = h.as_slices();
    if b.is_empty() { a.into() } else { std::borrow::Cow::Owned(h.iter().copied().collect()) }
}

fn proc_list(ui: &mut Ui, list: &[crate::metrics::processes::ProcInfo], mode: ProcMode, n: usize, by_vram: Option<bool>) {
    ui.proc_section_sorted(&t("popup.top_processes"), by_vram);
    ui.processes(list, mode, n);
}

fn smt_text(state: Smt) -> String {
    t(match state {
        Smt::Unsupported => "popup.smt_unsupported",
        Smt::Disabled => "popup.smt_disabled",
        Smt::Enabled => "popup.smt_enabled",
    })
}

fn draw_cpu(ui: &mut Ui, m: &MetricsData) {
    // the name on the left, the temperature (where known) on the right
    let temp = m.cpu_temp.map(|c| fmt_temp(c, ui.t.temp_f)).unwrap_or_default();
    if m.cpu_socket_names.len() > 1 {
        // several physical processors: each one under the title with its own load
        let lines: Vec<(String, String, Color, Option<Action>)> = m
            .cpu_socket_names
            .iter()
            .enumerate()
            .map(|(p, name)| {
                let (sum, count) = m.cpu_cores.iter().zip(&m.cpu_packages)
                    .filter(|(_, k)| **k as usize == p)
                    .fold((0.0, 0), |(sum, n), (load, _)| (sum + *load, n + 1));
                let load = if count == 0 { String::new() } else { pct(sum / count as f32) };
                (name.clone(), load, ui.t.text, None)
            })
            .collect();
        ui.title_list(&t("popup.cpus"), &temp, &lines);
    } else if m.cpu_name.is_empty() {
        ui.title_r(&t("popup.cpu"), &m.cpu_name, &temp);
    } else {
        // the model in full text colour with the temperature on its line, as the GPU popup does
        ui.title_list(&t("popup.cpu"), "", &[(m.cpu_name.clone(), temp, ui.t.text, None)]);
    }
    let hist = history_slice(ui.history.map_or(&m.cpu_history, |h| &h.cpu));
    let cpu_color = ui.t.chart_color(Kind::Cpu, 0.0);
    ui.chart(&hist, 70.0, cpu_color);
    ui.probe(&[(&hist, cpu_color)], |at| at(hist.len()).map(|i| format!("{}: {}", t("popup.load"), pct(hist[i]))).unwrap_or_default());
    let text = ui.t.text;
    ui.frow("cpu.load", true, &t("popup.load"), &pct(m.cpu_total), ui.t.usage(m.cpu_total, text));
    // kernel / programs in one line: who is busy
    ui.frow("cpu.system_user", true, &format!("{} / {}", t("popup.system"), t("popup.user")), &format!("{} / {}", pct(m.cpu_system), pct(m.cpu_user)), text);
    let x = &m.sys;
    if m.cpu_hybrid() {
        // load and current clock per core class
        let (pn, en, pl, el) = m.cpu_pe();
        let top = m.cpu_classes.iter().copied().max().unwrap_or(0);
        let low = m.cpu_classes.iter().copied().min().unwrap_or(0);
        ui.frow("cpu.p_cores", true, &tf("popup.p_cores", &[("n", &pn.to_string())]), &with_clock(pct(pl), m.cpu_clock(Some(top))), text);
        ui.frow("cpu.e_cores", true, &tf("popup.e_cores", &[("n", &en.to_string())]), &with_clock(pct(el), m.cpu_clock(Some(low))), text);
    } else if let Some(mhz) = m.cpu_clock(None) {
        ui.frow("cpu.clock", true, &t("popup.clock"), &clock_text(mhz), text);
    }
    // held back by heat, power or firmware limits (shown only while it bites)
    if let Some(v) = x.perf_limit.filter(|v| *v < 0.995) {
        ui.frow("cpu.perf_limit", true, &t("popup.perf_limit"), &pct(v), RED);
    }
    if x.processes > 0 {
        ui.frow("cpu.procs_threads", true, &t("popup.procs_threads"), &format!("{} / {}", grouped(x.processes as u64), grouped(x.threads as u64)), text);
    }
    ui.frow("cpu.idle", false, &t("popup.idle"), &pct((1.0 - m.cpu_total).max(0.0)), text);
    if x.processes > 0 {
        ui.frow("cpu.handles", false, &t("popup.handles"), &grouped(x.handles as u64), text);
    }
    if x.uptime_secs > 0 {
        ui.frow("cpu.uptime", false, &t("popup.uptime"), &uptime_text(x.uptime_secs), text);
    }
    if let Some(v) = x.ctx_switches {
        ui.frow("cpu.ctx_switches", false, &t("popup.ctx_switches"), &format!("{}{}", grouped(v.round() as u64), unit("per_s")), text);
    }
    if let Some(v) = x.interrupts {
        let mut value = format!("{}{}", grouped(v.round() as u64), unit("per_s"));
        if let (Some(dpc), Some(irq)) = (x.dpc_time, x.interrupt_time) {
            value.push_str(&format!(" · DPC {:.1}% · ISR {:.1}%", dpc * 100.0, irq * 100.0));
        }
        ui.frow("cpu.interrupts", false, &t("popup.interrupts"), &value, text);
    }
    if m.cpu_sockets > 1 {
        ui.frow("cpu.sockets", false, &t("popup.sockets"), &m.cpu_sockets.to_string(), text);
    }
    let c = &m.sys.cpu;
    if let Some(bytes) = c.last_level_cache() {
        ui.frow_x("cpu.cache", false, &t("popup.cache"), &format_bytes(bytes), text, Extra::LabelTip("popup.cache_tip"));
    }
    if let Some(state) = c.smt {
        ui.frow_x("cpu.smt", false, &t("popup.smt"), &smt_text(state), text, Extra::LabelTip("popup.smt_tip"));
    }
    match (c.base_mhz, c.max_mhz) {
        (Some(b), Some(x)) if x > b => {
            ui.frow("cpu.base_clock", false, &t("popup.base_max_clock"), &format!("{} / {}", clock_text(b), clock_text(x)), text);
        }
        (Some(b), _) => {
            ui.frow("cpu.base_clock", false, &t("popup.base_clock"), &clock_text(b), text);
        }
        _ => {}
    }
    // under a hypervisor (Hyper-V, VBS) Windows reports the firmware switch as off
    if c.hypervisor {
        ui.frow("cpu.virtualization", false, &t("popup.virtualization"), &t("popup.hypervisor"), text);
    } else if let Some(v) = c.virtualization {
        ui.frow("cpu.virtualization", false, &t("popup.virtualization"), &t(if v { "popup.enabled" } else { "popup.disabled" }), text);
    }
    ui.fold_card("more:cpu");
    let sockets = if m.cpu_sockets > 1 { tf("popup.sockets_suffix", &[("n", &m.cpu_sockets.to_string())]) } else { String::new() };
    if m.cpu_hybrid() {
        let (pn, en, _, _) = m.cpu_pe();
        ui.section(&tf("popup.cores_pe", &[("p", &pn.to_string()), ("e", &en.to_string()), ("sockets", &sockets)]));
    } else {
        ui.section(&tf("popup.cores", &[("n", &m.cpu_cores.len().to_string()), ("sockets", &sockets)]));
    }
    let breaks = m.cpu_breaks();
    ui.cores(&m.cpu_cores, &m.cpu_classes, &breaks, &m.cpu_smt, &m.cpu_ids);
    proc_list(ui, &m.top_cpu, ProcMode::Cpu, m.top_n, None);
}

fn memory_rows(ui: &mut Ui, m: &MetricsData) {
    let text = ui.t.text;
    ui.frow("mem.usage", true, &t("popup.usage"), &pct(m.mem.pct), ui.t.usage(m.mem.pct, text));
    ui.frow("mem.used", true, &t("popup.used"), &format_bytes(m.mem.used), text);
    ui.frow("mem.free", true, &t("popup.free"), &format_bytes(m.mem.total.saturating_sub(m.mem.used)), text);
    ui.frow("mem.committed", true, &t("popup.committed"), &format!("{} / {}", format_bytes(m.mem.commit_used), format_bytes(m.mem.commit_total)), text);
    if m.sys.pagefile_total > 0 {
        ui.frow("mem.pagefile", false, &t("popup.pagefile"), &format!("{} / {}", format_bytes(m.sys.pagefile_used), format_bytes(m.sys.pagefile_total)), text);
    }
    if m.sys.hw_reserved >= 1024 * 1024 {
        ui.frow("mem.hw_reserved", false, &t("popup.hw_reserved"), &format_bytes(m.sys.hw_reserved), text);
    }
    if let Some(ecc) = m.mem_ecc {
        ui.frow("mem.ecc", false, &t("popup.ecc"), &t(if ecc { "popup.yes" } else { "popup.no" }), text);
    }
}

fn draw_mem(ui: &mut Ui, m: &MetricsData) {
    let total = tf("popup.total", &[("size", &format_bytes(m.mem.total))]);
    let mut line = match &m.mem_summary {
        Some(s) => format!("{total} · {s}"),
        None => total,
    };
    if let Some(n) = m.mem_channels {
        line.push_str(&format!(" · {}", tf("popup.channels", &[("n", &n.to_string())])));
    }
    ui.title(&t("popup.memory"), &line);
    let hist = history_slice(ui.history.map_or(&m.mem_history, |h| &h.mem));
    let mem_color = ui.t.chart_color(Kind::Mem, 0.0);
    ui.chart(&hist, 70.0, mem_color);
    let total = m.mem.total;
    ui.probe(&[(&hist, mem_color)], |at| at(hist.len()).map(|i| format!("{}: {} \u{00B7} {}", t("popup.usage"), pct(hist[i]), format_bytes((hist[i].clamp(0.0, 1.0) as f64 * total as f64) as u64))).unwrap_or_default());
    memory_rows(ui, m);
    ui.fold_card("more:mem");
    if m.mem_processes > 0 {
        // where the physical memory goes: process private sets, kernel pools, the rest of "used"
        // (driver-locked pages such as VM memory, shared/mapped pages, hardware reserved) and
        // what is still available (the standby file cache lives in there)
        let kernel = m.mem_kernel_paged + m.mem_kernel_nonpaged;
        let other = m.mem.used.saturating_sub(m.mem_processes).saturating_sub(kernel);
        let available = m.mem.total.saturating_sub(m.mem.used);
        ui.breakdown_section(&t("popup.where_it_goes"));
        let parts = [
            // red, not the accent: a dark system accent vanishes on the dark popup
            (t("popup.processes_private"), m.mem_processes, Color::rgb(0xFF, 0x45, 0x3A)),
            (t("popup.kernel_pools"), kernel, Color::rgb(0xAF, 0x52, 0xDE)),
            (t("popup.other_memory"), other, Color::rgb(0xFF, 0x95, 0x00)),
            (t("popup.available_memory"), available, ui.t.dim.alpha(0.45)),
        ];
        ui.card(|ui| {
            // the pie with its legend, or just one bar whose parts name themselves on hover
            if ui.mem_bar {
                ui.stacked_bar(&parts);
            } else {
                ui.pie(&parts);
            }
            ui.row(&t("popup.file_cache"), &format_bytes(m.mem_cache));
        });
    }
    proc_list(ui, &m.top_mem, ProcMode::Mem, m.top_n, None);
}

fn draw_gpu(ui: &mut Ui, m: &MetricsData) {
    let temp = m.gpu_perf.temp.map(|c| fmt_temp(c, ui.t.temp_f)).unwrap_or_default();
    if m.gpu_adapters.is_empty() {
        ui.title_r(&t("popup.gpu"), &m.gpu_name, &temp);
    } else {
        // every adapter under the title, the temperature on the right (the sensors are read for
        // the shown one only, an iGPU has none worth showing); the shown one is bright, a click
        // switches the popup and the widget to another
        let primary = m.gpu_primary.as_ref().map(|p| p.luid);
        let several = m.gpu_adapters.len() > 1;
        let lines: Vec<(String, String, Color, Option<Action>)> = m
            .gpu_adapters
            .iter()
            .map(|a| {
                let shown = Some(a.luid) == primary;
                let right = if shown && a.dedicated >= 512 * 1024 * 1024 { temp.clone() } else { String::new() };
                let color = if shown { ui.t.text } else { ui.t.dim };
                let action = (several && !shown).then(|| Action::SelectGpu(a.name.clone()));
                // the card's own memory next to its name: "AMD Radeon RX 9070 XT · 16 GiB"
                let name = match vram_size(a.dedicated) {
                    Some(size) => format!("{} \u{00B7} {size}", a.name),
                    None => a.name.clone(),
                };
                (name, right, color, action)
            })
            .collect();
        let key = if m.gpu_adapters.len() > 1 { "popup.gpus" } else { "popup.gpu" };
        ui.title_list(&t(key), "", &lines);
    }
    // the load filled, the video memory in use as a line over it in the memory colour
    let hist = history_slice(ui.history.map_or(&m.gpu_history, |h| &h.gpu));
    let vram = history_slice(ui.history.map_or(&m.vram_history, |h| &h.vram));
    let load_color = ui.t.chart_color(Kind::Gpu, 0.0);
    // the memory module's colour, or orange where it is the same as the GPU's (both the accent)
    let mem_color = ui.t.chart_color(Kind::Mem, 0.0);
    let vram_color = if mem_color == load_color { Color::rgb(0xFF, 0x95, 0x00) } else { mem_color };
    ui.chart_with_line(&hist, &vram, 70.0, load_color, vram_color);
    // Convert video memory usage to bytes using the selected adapter's capacity.
    let vram_size = m.gpu_primary.as_ref().map(|a| a.dedicated).filter(|d| *d > 0).unwrap_or(m.vram_total);
    ui.probe(&[(&hist, load_color), (&vram, vram_color)], |at| {
        let mut parts = Vec::new();
        if let Some(i) = at(hist.len()) {
            parts.push(format!("{}: {}", t("popup.load"), pct(hist[i])));
        }
        if let Some(i) = at(vram.len()) {
            let used = (vram[i].clamp(0.0, 1.0) as f64 * vram_size as f64) as u64;
            parts.push(format!("{}: {} ({})", t("popup.video_memory"), format_bytes(used), pct(vram[i])));
        }
        parts.join(" \u{00B7} ")
    });
    let text = ui.t.text;
    match m.gpu {
        Some(v) => ui.frow("gpu.load", true, &t("popup.load"), &pct(v), ui.t.usage(v, text)),
        None => ui.frow("gpu.load", true, &t("popup.load"), &t("popup.na"), text),
    }
    // what the shown adapter is busy with; the load above is its busiest engine
    for &(engine, v) in &m.gpu_engines {
        use crate::metrics::gpu::Engine;
        let (key, default_on, label) = match engine {
            Engine::Graphics => ("gpu.engine_3d", true, "3D".to_string()),
            Engine::Compute => ("gpu.engine_compute", true, t("popup.engine_compute")),
            Engine::Copy => ("gpu.engine_copy", true, t("popup.engine_copy")),
            Engine::Decode => ("gpu.engine_decode", true, t("popup.engine_decode")),
            Engine::Encode => ("gpu.engine_encode", true, t("popup.engine_encode")),
            Engine::Codec => ("gpu.engine_codec", true, t("popup.engine_codec")),
            Engine::Other => ("gpu.engine_other", false, t("popup.engine_other")),
        };
        ui.frow_x(key, default_on, &label, &pct(v), ui.t.usage(v, text), Extra::Bar(v));
    }
    // memory of the primary adapter in use: "1.2 / 5.9 GiB · shared 0.4 GiB"
    let primary = m.gpu_primary.as_ref().and_then(|p| m.gpu_adapters.iter().find(|a| a.luid == p.luid));
    let adapter_mem = primary.map(adapter_mem).unwrap_or_default();
    if !adapter_mem.is_empty() {
        ui.frow("gpu.video_memory", true, &t("popup.video_memory"), &adapter_mem, text);
    }
    // whatever the driver reports (D3DKMT perf data). Clocks and power keep their rows from the
    // start, with a dash until the first reading, so the popup does not grow under the pointer;
    // a local reading keeps its last value until the next one (see Perf::or)
    let p = m.gpu_perf;
    let fixed = !m.gpu_adapters.is_empty();
    const DASH: &str = "\u{2014}";
    match p.core_mhz {
        Some(mhz) => ui.frow("gpu.clock", true, &t("popup.clock"), &clock_now_max(mhz, p.core_max_mhz), text),
        None if fixed => ui.frow("gpu.clock", true, &t("popup.clock"), DASH, text),
        None => {}
    }
    match p.mem_mhz {
        Some(mhz) => ui.frow("gpu.mem_clock", true, &t("popup.mem_clock"), &clock_now_max(mhz, p.mem_max_mhz), text),
        None if fixed => ui.frow("gpu.mem_clock", true, &t("popup.mem_clock"), DASH, text),
        None => {}
    }
    let power = match (p.power_w, p.power_limit_w, p.power) {
        (Some(w), Some(l), _) => Some(format!("{} / {l:.0} {}", watts(w), unit("w"))),
        (Some(w), None, _) => Some(format!("{} {}", watts(w), unit("w"))),
        (None, _, Some(v)) => Some(tf("popup.power_budget", &[("pct", &pct(v))])),
        _ if fixed => Some(DASH.to_string()),
        _ => None,
    };
    if let Some(v) = power {
        ui.frow("gpu.power", true, &t("popup.power"), &v, text);
    }
    if let Some(h) = p.hotspot {
        // the hottest point of the die; the tooltip says what the gap to the core reading means
        // the guidance ranges follow the selected unit: they are differences, not readings
        let tip = tf("popup.hotspot_tip", &[("gap", &fmt_delta(5.0, 15.0, ui.t.temp_f)), ("big", &fmt_delta(20.0, 30.0, ui.t.temp_f))]);
        ui.frow_x("gpu.hotspot", true, &t("popup.hotspot"), &fmt_temp(h, ui.t.temp_f), text, Extra::Tip(tip));
    }
    if let Some(c) = p.mem_temp {
        ui.frow("gpu.mem_temp", true, &t("popup.mem_temp"), &fmt_temp(c, ui.t.temp_f), text);
    }
    let fan = match (p.fan_pct, p.fans.text()) {
        (Some(f), Some(r)) => Some(format!("{f}% · {r} {}", unit("rpm"))),
        (Some(f), None) => Some(format!("{f}%")),
        (None, Some(r)) => Some(format!("{r} {}", unit("rpm"))),
        _ => None,
    };
    if let Some(v) = fan {
        ui.frow("gpu.fan", false, &t("popup.fan"), &v, text);
    }
    // "PCIe 3.0 x16 (max 3.0 x16) · 1.2 GiB/s"
    let mut link = String::new();
    if let (Some(g), Some(w)) = (p.pcie_gen, p.pcie_width) {
        link = format!("{}.0 x{w}", g);
        if let (Some(mg), Some(mw)) = (p.pcie_max_gen, p.pcie_max_width) {
            if (mg, mw) != (g, w) {
                link.push_str(&format!(" ({})", tf("popup.max", &[("v", &format!("{mg}.0 x{mw}"))])));
            }
        }
    }
    if let Some(bw) = p.pcie_bw {
        if !link.is_empty() {
            link.push_str(" · ");
        }
        link.push_str(&format_bytes_rate(bw));
    }
    if !link.is_empty() {
        ui.frow("gpu.pcie", false, "PCIe", &link, text);
    }
    if let Some(bw) = p.mem_bw {
        ui.frow("gpu.mem_bandwidth", false, &t("popup.mem_bandwidth"), &format_bytes_rate(bw), text);
    }
    if let Some(a) = &m.gpu_primary {
        if a.vendor_id != 0 {
            let vendor = a.vendor();
            let ids = format!("{:04X}:{:04X}", a.vendor_id, a.device_id);
            ui.frow("gpu.vendor_device", false, &t("popup.vendor_device"), &if vendor.is_empty() { ids } else { format!("{vendor} {ids}") }, text);
        }
        if !a.driver.is_empty() {
            ui.frow("gpu.driver", false, &t("popup.driver"), &a.driver, text);
        }
    }
    ui.fold_card("more:gpu");
    // DXGI usage is this process's own; the adapter counters above replace it locally
    if adapter_mem.is_empty() {
        ui.card(|ui| {
            if m.vram_budget > 0 {
                let frac = m.vram_used as f32 / m.vram_budget as f32;
                ui.bar_row(&t("popup.video_memory"), frac, &format!("{} / {}", format_bytes(m.vram_used), format_bytes(m.vram_budget)), ui.t.accent);
            }
            if m.vram_total > 0 {
                ui.row(&t("popup.dedicated"), &format_bytes(m.vram_total));
            }
        });
    }
    if m.gpu_available {
        proc_list(ui, &m.top_gpu, ProcMode::Gpu, m.top_n, Some(ui.gpu_by_vram));
    }
}

/// NPUs and compute-only accelerators: each one under the title with its own load, the busiest
/// one's load filled in the chart with the memory in use as a line over it, and the apps on them.
fn draw_npu(ui: &mut Ui, m: &MetricsData) {
    use crate::metrics::npu::AccelKind;
    let several = m.npus.len() > 1;
    let lines: Vec<(String, String, Color, Option<Action>)> = m
        .npus
        .iter()
        .map(|a| {
            // a card with memory of its own says how much, as a GPU does
            let name = match vram_size(a.dedicated) {
                Some(size) => format!("{} \u{00B7} {size}", a.name),
                None => a.name.clone(),
            };
            let right = if several { a.load.map(pct).unwrap_or_default() } else { String::new() };
            (name, right, ui.t.text, None)
        })
        .collect();
    let key = if m.npus.iter().any(|a| a.kind == AccelKind::Compute) { "popup.accelerators" } else { "popup.npu" };
    ui.title_list(&t(key), "", &lines);
    let hist = history_slice(ui.history.map_or(&m.npu_history, |h| &h.npu));
    let mem = history_slice(ui.history.map_or(&m.npu_mem_history, |h| &h.npu_mem));
    let load_color = ui.t.chart_color(Kind::Npu, 0.0);
    let mem_color = ui.t.chart_color(Kind::Mem, 0.0);
    let mem_color = if mem_color == load_color { Color::rgb(0xFF, 0x95, 0x00) } else { mem_color };
    ui.chart_with_line(&hist, &mem, 70.0, load_color, mem_color);
    let total: u64 = m.npus.iter().filter_map(|a| a.memory()).map(|x| x.1).sum();
    ui.probe(&[(&hist, load_color), (&mem, mem_color)], |at| {
        let mut parts = Vec::new();
        if let Some(i) = at(hist.len()) {
            parts.push(format!("{}: {}", t("popup.load"), pct(hist[i])));
        }
        if let Some(i) = at(mem.len()) {
            let used = (mem[i].clamp(0.0, 1.0) as f64 * total as f64) as u64;
            parts.push(format!("{}: {} ({})", t("popup.memory"), format_bytes(used), pct(mem[i])));
        }
        parts.join(" \u{00B7} ")
    });
    let text = ui.t.text;
    match m.npu {
        Some(v) => ui.frow("npu.load", true, &t("popup.load"), &pct(v), ui.t.usage(v, text)),
        None => ui.frow("npu.load", true, &t("popup.load"), &t("popup.na"), text),
    }
    // "1.1 / 47.2 GiB": the system memory an NPU works in, a card's own memory
    let (used, total) = m.npus.iter().filter_map(|a| a.memory()).fold((0u64, 0u64), |s, x| (s.0 + x.0, s.1 + x.1));
    if total > 0 {
        let shared = m.npus.iter().all(|a| a.dedicated == 0);
        let value = format!("{} / {}", format_bytes(used), format_bytes(total));
        let value = if shared { format!("{} {value}", t("popup.shared")) } else { value };
        ui.frow("npu.memory", true, &t("popup.memory"), &value, text);
    }
    if let [a] = &m.npus[..] {
        let ids = format!("{:04X}:{:04X}", a.vendor_id, a.device_id);
        let vendor = a.vendor();
        ui.frow("npu.vendor_device", false, &t("popup.vendor_device"), &if vendor.is_empty() { ids } else { format!("{vendor} {ids}") }, text);
        if !a.driver.is_empty() {
            ui.frow("npu.driver", false, &t("popup.driver"), &a.driver, text);
        }
    }
    ui.fold_card("more:npu");
    proc_list(ui, &m.top_npu, ProcMode::Gpu, m.top_n, None);
}

/// A card's dedicated video memory, rounded to whole GiB where possible.
fn vram_size(bytes: u64) -> Option<String> {
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    let gib = bytes as f64 / GIB;
    if gib >= 1.0 {
        Some(format!("{} {}", gib.round() as u64, unit("gb")))
    } else if bytes >= 512 * 1024 * 1024 {
        Some(format_bytes(bytes))
    } else {
        None
    }
}

/// Adapter memory in use where the counters have it: "1.2 / 5.9 GiB · shared 0.4 GiB"; an iGPU's
/// small dedicated carve-out stays empty, only its shared use is shown then. "" when unknown.
fn adapter_mem(a: &crate::metrics::gpu::AdapterInfo) -> String {
    let mut parts: Vec<String> = Vec::new();
    match (a.dedicated > 0, a.dedicated_used) {
        (true, Some(0)) if a.shared_used.is_some_and(|u| u >= 1024 * 1024) => {}
        (true, Some(u)) => parts.push(format!("{} / {}", format_bytes(u), format_bytes(a.dedicated))),
        _ => {}
    }
    if let Some(u) = a.shared_used.filter(|u| *u >= 1024 * 1024 || a.dedicated == 0) {
        parts.push(format!("{} {}", t("popup.shared"), format_bytes(u)));
    }
    parts.join(" \u{00B7} ")
}

/// Watts without a fraction above 10 W, one decimal below, two below 1 W.
fn watts(w: f32) -> String {
    if w < 10.0 {
        format!("{w:.1}")
    } else {
        format!("{w:.0}")
    }
}

/// "1100 / 1366 MHz": the current clock and the card's maximum where known (the GPU drops to its
/// lowest step at idle, so the current one alone says little).
fn clock_now_max(now: u32, max: Option<u32>) -> String {
    match max.filter(|m| *m > 0) {
        Some(m) => format!("{now} / {m} {}", unit("mhz")),
        None => format!("{now} {}", unit("mhz")),
    }
}

fn draw_net(ui: &mut Ui, m: &MetricsData) {
    let line = if m.net_ip.is_empty() { m.net_iface.clone() } else { format!("{} · {}", m.net_iface, m.net_ip) };
    // link speed of the interface in the title, on the right
    let speed = m.net_ifaces.iter().find(|i| i.alias == m.net_iface).map(|i| i.speed).filter(|s| *s > 0).map(link_speed).unwrap_or_default();
    ui.title_r(&t("popup.network"), &line, &speed);
    // the two values over the graph switch their lines on and off
    ui.rates(m, true);
    if !m.net_ifaces.is_empty() {
        interfaces(ui, m);
    }
    ui.section(&t("popup.since_start"));
    ui.card(|ui| {
        let mut totals = [("popup.received", m.net_total_rx), ("popup.sent", m.net_total_tx)];
        if ui.t.net_upload_first {
            totals.swap(0, 1);
        }
        for (key, total) in totals {
            ui.row(&t(key), &format_bytes(total));
        }
    });
    match m.net_process_status {
        NetStatus::Ready => proc_list(ui, &m.top_net, ProcMode::Net, m.top_n, None),
        status => {
            *ui.frozen = None;
            ui.locks.clear();
            ui.icons.retain_instances(&[]);
            // Keep the section title above the explanation, without table controls.
            ui.section(&t("popup.top_processes"));
            let key = match status {
                NetStatus::AccessDenied => "popup.net_access_denied",
                NetStatus::Unavailable => "popup.net_unavailable",
                _ => "popup.collecting",
            };
            ui.wrapped(&t(key), ui.t.dim);
        }
    }
}

/// RobotoMono Nerd Font's not-equal-variant icon.
const DISCONNECTED_ICON: &str = "\u{f098e}";

/// The adapter stays clickable. Only the status icon shows the disconnect tooltip.
fn disconnected_interface(ui: &mut Ui, name: &str, enabled: bool) {
    // Centre the visible strokes, not the font's much taller line box.
    let symbol = ui.font(18.0, FW_NORMAL);
    let side = ui.t.s(14.0);
    let label_color = ui.on_off(ui.t.text, enabled);
    let icon_color = ui.on_off(ui.t.text.alpha(0.8), enabled);
    let status = t("popup.disconnected");
    let w = ui.c.measure_text(DISCONNECTED_ICON, symbol).0;
    let (ink_top, ink_h) = ui.c.ink_bounds_y(DISCONNECTED_ICON, symbol);
    if w == 0 || ink_h == 0 || w > side || ink_h > side {
        ui.row_lv(name, &status, label_color, ui.on_off(ui.t.dim, enabled));
        return;
    }
    let font = ui.font(BODY_DIP, FW_NORMAL);
    let th = ui.c.measure_text(name, font).1;
    let height = th.max(side);
    let x = ui.x0 + ui.w - side;
    let y = ui.y + (height - side) / 2;
    ui.clipped(name, ui.x0, ui.y + (height - th) / 2, ui.w - side - ui.t.s(8.0), font, label_color);
    ui.c.draw_text(DISCONNECTED_ICON, x + (side - w) / 2, y + (side - ink_h) / 2 - ink_top, symbol, icon_color);
    ui.tips_for_rect(x, y, side, side, status);
    ui.y += height + ui.t.s(ROW_GAP_DIP);
}

/// Every network interface as a card; a click counts it in the graph or not.
fn interfaces(ui: &mut Ui, m: &MetricsData) {
    let bits = ui.t.net_bits;
    ui.section(&t("popup.interfaces"));
    for i in &m.net_ifaces {
        let start = ui.y;
        // A connected adapter excluded from the graph still has copyable addresses.
        // Register those hits before the whole-card toggle.
        ui.card(|ui| {
            let name = if i.description.is_empty() { &i.alias } else { &i.description };
            if !i.up {
                // Windows can still return link-local addresses or cached Wi-Fi details.
                return disconnected_interface(ui, name, i.enabled);
            }
            let rx = format_net_rate(i.rx_bps, bits);
            let tx = format_net_rate(i.tx_bps, bits);
            let value = if ui.t.net_upload_first { format!("↑ {tx} / ↓ {rx}") } else { format!("↓ {rx} / ↑ {tx}") };
            let color = ui.on_off(ui.t.text, i.enabled);
            ui.row_lv(name, &value, color, color);
            // one line each: IPv4 addresses (every one copies on click), MAC (copies), link speed
            let dc = ui.on_off(ui.t.dim, i.enabled);
            if !i.ssid.is_empty() {
                // Wi-Fi: the network joined
                ui.info_row(&[(i.ssid.clone(), None)], "", dc);
            }
            if !i.ip.is_empty() {
                // shown as "10.10.24.30/24", copied without the prefix length
                let ips: Vec<(String, Option<String>)> = i.ip.split(", ").map(|a| (a.to_string(), Some(a.split('/').next().unwrap_or(a).to_string()))).collect();
                ui.info_row(&ips, ", ", dc);
            }
            if !i.mac.is_empty() {
                ui.info_row(&[(i.mac.clone(), Some(i.mac.clone()))], "", dc);
            }
            if i.speed > 0 {
                // Wi-Fi: "150 Mbit/s (802.11n, 2.4 GHz)"
                let speed = if i.wifi.is_empty() { link_speed(i.speed) } else { format!("{} ({})", link_speed(i.speed), i.wifi) };
                ui.info_row(&[(speed, None)], "", dc);
            }
        });
        ui.clickable_card(start, Action::ToggleNet(i.alias.clone()));
    }
}

fn draw_disk(ui: &mut Ui, m: &MetricsData) {
    let line = match m.disks.len() {
        0 => String::new(),
        1 => m.disks[0].model.clone(),
        n => tf("popup.physical_disks_n", &[("n", &n.to_string())]),
    };
    let key = if m.disks.len() > 1 { "popup.disks" } else { "popup.disk" };
    ui.title(&t(key), &line);
    ui.rates(m, false);
    if !m.disks.is_empty() {
        physical_disks(ui, m);
    }
    if !m.drives.is_empty() {
        volumes(ui, m);
    }
    proc_list(ui, &m.top_io, ProcMode::Io, m.top_n, None);
}

/// Every physical disk as a card: "NVMe · 1 TiB · 38 °C"; rates, activity, SSD / TRIM, serial and
/// firmware open with a click on the name or the chevron, the rest of the card counts the disk in
/// the graph or not.
fn physical_disks(ui: &mut Ui, m: &MetricsData) {
    ui.section(&t("popup.physical_disks"));
    for d in &m.disks {
        let mut parts: Vec<String> = Vec::new();
        if !d.bus.is_empty() {
            parts.push(d.bus.to_string());
        }
        if d.size > 0 {
            parts.push(format_bytes(d.size));
        }
        if let Some(c) = d.temp {
            parts.push(fmt_temp(c, ui.t.temp_f));
        }
        let start = ui.y;
        ui.card(|ui| {
            let (lc, vc) = (ui.on_off(ui.t.text, d.enabled), ui.on_off(ui.t.dim, d.enabled));
            let key = format!("disk:{}", d.model);
            let open = ui.expanded.contains(&key);
            let (f, fs) = (ui.font(BODY_DIP, FW_NORMAL), ui.font(CAPTION_DIP, FW_NORMAL));
            let chev = ui.t.s(12.0);
            let top = ui.y;
            let (nw, h) = ui.clipped(&d.model, ui.x0, ui.y, ui.w - chev - ui.t.s(8.0), f, lc);
            ui.chevron(ui.x0 + ui.w - chev, top + h / 2, open, vc);
            let side = ui.t.s(8.0);
            ui.hits.push(Hit { x: ui.x0, y: top, w: nw + ui.t.s(4.0), h, action: Action::Expand(key.clone()) });
            ui.hits.push(Hit { x: ui.x0 + ui.w - chev - side, y: top - ui.t.s(4.0), w: chev + side + side.min(ui.inset), h: h + side, action: Action::Expand(key) });
            ui.y += h + ui.t.s(1.0);
            let (_, h) = ui.clipped(&parts.join(" \u{00B7} "), ui.x0, ui.y, ui.w, fs, vc);
            ui.y += h + ui.t.s(3.0);
            if !open {
                return;
            }
            ui.space(3.0);
            ui.divider();
            // the disk's own rates and activity
            let value = ui.on_off(ui.t.text, d.enabled);
            ui.row_lv(&t("popup.read_write"), &format!("{} / {}", format_bytes_rate(d.read_bps), format_bytes_rate(d.write_bps)), vc, value);
            if let Some(a) = d.active {
                // "12% · 0.4 ms · 150 IOPS"
                let mut text = format!("{} · {:.1} {} · {} IOPS", pct(a), d.latency_ms.unwrap_or(0.0), unit("ms"), grouped(d.iops.unwrap_or(0.0).round() as u64));
                if let Some(q) = d.queue.filter(|q| *q >= 1.0) {
                    text.push_str(&format!(" · {}", tf("popup.queue", &[("n", &format!("{q:.0}"))])));
                }
                ui.row_lv(&t("popup.activity"), &text, vc, value);
            }
            // SSD / HDD and TRIM, serial (copies on click), firmware
            let mut segs: Vec<(String, Option<String>)> = Vec::new();
            match d.ssd {
                Some(true) => segs.push((if d.trim == Some(true) { "SSD (TRIM)".to_string() } else { "SSD".to_string() }, None)),
                Some(false) => segs.push(("HDD".to_string(), None)),
                None => {}
            }
            if !d.serial.is_empty() {
                segs.push((format!("S/N {}", d.serial), Some(d.serial.clone())));
            }
            if !d.firmware.is_empty() {
                segs.push((format!("FW {}", d.firmware), None));
            }
            if !segs.is_empty() {
                ui.info_row(&segs, " · ", vc);
            }
        });
        ui.clickable_card(start, Action::ToggleDisk(d.model.clone()));
    }
}

/// The volumes with what is free on them.
fn volumes(ui: &mut Ui, m: &MetricsData) {
    ui.section(&t("popup.drives"));
    ui.card(|ui| {
        for d in &m.drives {
            let used = d.total.saturating_sub(d.free);
            let frac = used as f32 / d.total.max(1) as f32;
            let mut label = if d.label.is_empty() { d.name.clone() } else { format!("{} {}", d.name, d.label) };
            // "(USB, exFAT)", "(NTFS)", "(DVD, UDF)"
            let tags: Vec<&str> = [d.kind, d.fs.as_str()].into_iter().filter(|s| !s.is_empty()).collect();
            if !tags.is_empty() {
                label.push_str(&format!(" ({})", tags.join(", ")));
            }
            if d.readonly {
                // nothing can be freed on read-only media: only the capacity
                ui.row_lv(&label, &tf("popup.total", &[("size", &format_bytes(d.total))]), ui.t.text, ui.t.dim);
                continue;
            }
            let (red, amber) = if ui.t.light { (Color::rgb(0xC4, 0x2B, 0x1C), Color::rgb(0xC1, 0x8A, 0x0A)) } else { (RED, YELLOW) };
            let col = if frac > 0.9 { red } else if frac > 0.8 { amber } else { ui.t.accent };
            ui.bar_row(&label, frac, &format_bytes(d.free), col);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::{ago, arrange, drop_slot, fmt_delta, fmt_temp, held, merge_order, series_index};

    #[test]
    fn card_padding_and_gap_scale_but_the_graph_border_stays_one_pixel() {
        use super::{Canvas, Ui};
        let (mut icons, mut locks, mut frozen) = (Default::default(), Vec::new(), None);
        let mut t = crate::widgets::test_theme(crate::widgets::ColorMode::Accent);
        let empty = std::collections::HashSet::new();
        let mut c = Canvas::new();
        for scale in [1.0, 1.25, 1.5, 2.0] {
            t.scale = scale;
            let w = t.s(272.0);
            c.resize(w, t.s(200.0));
            let mut ui = Ui::new(&mut c, &t, w, &mut icons, &mut locks, &mut frozen, &empty, &empty, &[]);
            ui.card(|_| {});
            assert_eq!(ui.y, 0);
            let pad = t.s(6.0);
            ui.card(|ui| {
                assert_eq!((ui.x0, ui.y, ui.w), (pad, pad, w - 2 * pad));
                ui.space(20.0);
            });
            let next = pad + t.s(20.0) + t.s(4.0) + t.s(6.0);
            assert_eq!(ui.y, next);
            ui.card_to(true, |ui| {
                assert_eq!(ui.y, next + pad);
                let (x, _, width, _) = ui.chart_box(70.0);
                assert_eq!((x, width), (1, w - 2));
            });
            assert_eq!(ui.y, next + pad + t.s(70.0) + 1 + t.s(6.0));
        }
    }

    #[test]
    fn popup_layout_follows_dpi_only() {
        use super::{Action, Canvas, FW_NORMAL, Kind, MetricsData, BODY_DIP, PAD_DIP, Ui, WIDTH_DIP, draw_kind};
        let data = MetricsData { net_history: [(5.0, 8.0), (12.0, 7.0)].into(), ..Default::default() };
        let (mut icons, mut locks, mut frozen) = (Default::default(), Vec::new(), None);
        let empty = std::collections::HashSet::new();
        let mut canvas = Canvas::new();
        for dpi in [96, 120, 144, 192] {
            let mut t = crate::widgets::test_theme(crate::widgets::ColorMode::Accent);
            t.scale = dpi as f32 / 96.0;
            let mut baseline = None;
            for &(size, _) in crate::FONT_SIZES {
                t.font_scale = size;
                let pad = t.s(PAD_DIP);
                let width = t.s(WIDTH_DIP) - 2 * pad;
                canvas.resize(width, t.s(900.0));
                canvas.clear();
                let mut ui = Ui::new(&mut canvas, &t, width, &mut icons, &mut locks, &mut frozen, &empty, &empty, &[]);
                draw_kind(&mut ui, Kind::Net, &data);
                assert_eq!(width + 2 * pad, t.s(300.0));
                assert_eq!(ui.font(BODY_DIP, FW_NORMAL).px, t.s(11.0));
                let caption_h = ui.c.measure_text("scale", ui.font(super::CAPTION_DIP, FW_NORMAL)).1 + t.s(3.0);
                assert_eq!(ui.charts[0].3 + caption_h + 2, t.s(70.0));
                let layout = (ui.y, ui.charts[0], ui.hits.iter().map(|h| (h.x, h.y, h.w, h.h)).collect::<Vec<_>>());
                assert_eq!(&layout, baseline.get_or_insert_with(|| layout.clone()));
                let mut buttons = ui.hits.iter().filter(|h| matches!(h.action, Action::ToggleNetSeries(_)));
                let left = buttons.next().unwrap();
                let right = buttons.next().unwrap();
                assert!(left.x >= 0 && left.x + left.w <= right.x && right.x + right.w <= width);
                assert!(left.y >= 0 && left.y + left.h <= ui.charts[0].1);
                println!("Network card at {dpi} DPI, font_scale {size}: {} x {} px", width + 2 * pad, ui.y + 2 * pad);
            }
        }
    }

    #[test]
    fn cpu_llc_uses_last_available_level_and_limits_the_tip_to_its_label() {
        use super::{BODY_DIP, Canvas, FW_NORMAL, Kind, MetricsData, Ui, draw_kind};
        use std::collections::HashSet;
        let mut data = MetricsData::default();
        for (levels, llc) in [
            ([0, 0, 0], None), ([64, 0, 0], Some(64)),
            ([64, 512, 0], Some(512)), ([64, 512, 256], Some(256)),
        ] {
            data.sys.cpu.cache = levels.to_vec();
            assert_eq!(data.sys.cpu.last_level_cache(), llc);
        }
        data.sys.cpu.cache = vec![1 << 20, 8 << 20, 32 << 20];
        let theme = crate::widgets::test_theme(crate::widgets::ColorMode::Accent);
        let mut canvas = Canvas::new();
        canvas.resize(360, 900);
        let none = HashSet::new();
        let open = HashSet::from(["more:cpu".to_owned()]);
        let pinned = HashSet::from(["cpu.cache".to_owned()]);
        for (lang, expected) in [("en", "Last Level Cache"), ("zh", "末级缓存（Last Level Cache）")] {
            crate::i18n::set_language(lang);
            assert_eq!(crate::i18n::t("popup.cache"), "LLC");
            for (expanded, flipped) in [(&open, &none), (&none, &pinned)] {
                let (mut icons, mut locks, mut frozen) = (Default::default(), Vec::new(), None);
                let mut ui = Ui::new(&mut canvas, &theme, 360, &mut icons, &mut locks, &mut frozen, expanded, flipped, &[]);
                draw_kind(&mut ui, Kind::Cpu, &data);
                let tip = ui.tips.iter().find(|t| t.text == expected).unwrap();
                let f = ui.font(BODY_DIP, FW_NORMAL);
                assert_eq!((tip.w, tip.h), ui.c.measure_text("LLC", f));
                assert!(tip.contains(tip.x, tip.y));
                assert!(!tip.contains(tip.x + tip.w, tip.y));
                assert!(!tip.contains(330, tip.y));
            }
        }
    }

    #[test]
    fn cpu_smt_uses_localized_states_and_a_label_only_tip_when_visible() {
        use super::{BODY_DIP, Canvas, FW_NORMAL, Kind, MetricsData, Smt, Ui, draw_kind, smt_text};
        use std::collections::HashSet;
        let mut data = MetricsData::default();
        data.sys.cpu.cache = vec![32 << 20];
        let theme = crate::widgets::test_theme(crate::widgets::ColorMode::Accent);
        let mut canvas = Canvas::new();
        canvas.resize(272, 900);
        let none = HashSet::new();
        let open = HashSet::from(["more:cpu".to_owned()]);
        let pinned = HashSet::from(["cpu.smt".to_owned()]);
        for (lang, tip_text, values) in [
            ("en", "Simultaneous Multithreading", ["Unsupported", "Supported, disabled", "Supported, enabled"]),
            ("zh", "同步多线程 (Simultaneous Multithreading)", ["不支持", "支持，已关闭", "支持，已启用"]),
        ] {
            crate::i18n::set_language(lang);
            assert_eq!(crate::i18n::t("popup.smt"), "SMT");
            assert_eq!([Smt::Unsupported, Smt::Disabled, Smt::Enabled].map(smt_text), values);
            for (state, expanded, flipped, visible) in [
                (Some(Smt::Enabled), &none, &none, false),
                (Some(Smt::Disabled), &open, &none, true),
                (Some(Smt::Unsupported), &none, &pinned, true),
                (None, &open, &none, false),
            ] {
                data.sys.cpu.smt = state;
                let (mut icons, mut locks, mut frozen) = (Default::default(), Vec::new(), None);
                let mut ui = Ui::new(&mut canvas, &theme, 272, &mut icons, &mut locks, &mut frozen, expanded, flipped, &[]);
                draw_kind(&mut ui, Kind::Cpu, &data);
                let row = ui.frows.iter().position(|r| r.key == "cpu.smt");
                let tip = ui.tips.iter().find(|t| t.text == tip_text);
                assert_eq!((row.is_some(), tip.is_some()), (visible, visible));
                if let (Some(row), Some(tip)) = (row, tip) {
                    if !expanded.is_empty() { assert_eq!(ui.frows[row - 1].key, "cpu.cache"); }
                    let f = ui.font(BODY_DIP, FW_NORMAL);
                    assert_eq!((tip.w, tip.h), ui.c.measure_text("SMT", f));
                    assert!(tip.contains(tip.x, tip.y));
                    assert!(!tip.contains(tip.x + tip.w, tip.y));
                }
            }
        }
    }

    #[test]
    fn card_value_uses_spare_space_and_preserves_overflow_tooltips() {
        use super::{Canvas, Ui, FW_NORMAL};
        let mut c = Canvas::new();
        c.resize(480, 120);
        let theme = crate::widgets::test_theme(crate::widgets::ColorMode::Accent);
        let (mut icons, mut locks, mut frozen) = (Default::default(), Vec::new(), None);
        let none = std::collections::HashSet::new();
        let mut ui = Ui::new(&mut c, &theme, 480, &mut icons, &mut locks, &mut frozen, &none, &none, &[]);
        let value = "5.0 GiB / 12 GiB · 共享 300 MiB";
        let f = ui.font(super::BODY_DIP, FW_NORMAL);
        ui.w = ui.c.measure_text("显存", f).0 + theme.s(8.0) + ui.c.measure_text(value, f).0;
        ui.row("显存", value);
        assert!(ui.tips.is_empty());
        ui.w -= 1;
        ui.row("显存", value);
        assert!(ui.tips.iter().any(|tip| tip.text == value));
    }

    #[test]
    #[ignore = "run alone to measure process-wide GUI resources"]
    fn repeated_card_redraws_release_gui_handles() {
        use windows::Win32::System::Threading::{GetCurrentProcess, GetGuiResources, GR_GDIOBJECTS, GR_USEROBJECTS};
        let pass = || {
            card_layout_keeps_history_and_fold_controls_at_both_scales();
            unsafe {
                let process = GetCurrentProcess();
                (GetGuiResources(process, GR_GDIOBJECTS), GetGuiResources(process, GR_USEROBJECTS))
            }
        };
        let start = pass();
        for _ in 0..40 {
            assert_eq!(pass(), start);
        }
        println!("320 offscreen card draws, stable GDI/USER counts {start:?}");
    }

    #[test]
    fn card_layout_keeps_history_and_fold_controls_at_both_scales() {
        use super::{Action, Canvas, Kind, MetricsData, Ui, draw_kind};
        let mut m = MetricsData {
            cpu_history: [0.2, 0.6, 0.1].into(),
            mem_history: [0.3, 0.4, 0.5].into(),
            net_history: [(5.0, 8.0), (12.0, 7.0)].into(),
            disk_history: [(9.0, 3.0), (17.0, 8.0)].into(),
            ..Default::default()
        };
        m.sys.cpu.smt = Some(super::Smt::Enabled);
        let (mut icons, mut locks, mut frozen) = (Default::default(), Vec::new(), None);
        let none = std::collections::HashSet::new();
        let expanded = ["more:cpu".to_owned(), "more:mem".to_owned()].into();
        let order = ["cpu.system_user".to_owned(), "cpu.load".to_owned()];
        let mut c = Canvas::new();
        for (lang, scale) in [("en", 1.0), ("zh", 1.5)] {
            crate::i18n::set_language(lang);
            let mut theme = crate::widgets::test_theme(crate::widgets::ColorMode::Accent);
            theme.scale = scale;
            let w = theme.s(super::WIDTH_DIP) - 2 * theme.s(super::PAD_DIP);
            c.resize(w, theme.s(1400.0));
            for kind in [Kind::Cpu, Kind::Mem, Kind::Net, Kind::Disk] {
                c.clear();
                let mut ui = Ui::new(&mut c, &theme, w, &mut icons, &mut locks, &mut frozen, &expanded, &none, &order);
                draw_kind(&mut ui, kind, &m);
                assert_eq!(ui.charts.len(), 1, "{kind:?}");
                let (x, y, cw, ch) = ui.charts[0];
                assert!(x >= 0 && x + cw <= w && y > 0 && y + ch <= ui.y);
                assert_eq!((ui.x0, ui.w, ui.inset), (0, w, 0));
                if matches!(kind, Kind::Cpu | Kind::Mem) {
                    assert!(ui.hits.iter().any(|h| matches!(h.action, Action::Expand(_))));
                    assert!(ui.hits.iter().any(|h| matches!(h.action, Action::ToggleRow(_))));
                }
                if kind == Kind::Cpu {
                    let row = |key| ui.frows.iter().find(|r| r.key == key).unwrap().y;
                    assert!(row("cpu.system_user") < row("cpu.load"));
                    assert!(ui.tips.iter().any(|tip| tip.text == crate::i18n::t("popup.smt_tip")));
                }
            }
        }
    }

    #[test]
    fn held_chart_only_freezes_the_active_module() {
        use super::{ChartHold, Kind, MetricsData};
        let mut m = MetricsData {
            samples: 3,
            cpu_history: [0.1, 0.2, 0.3].into(),
            net_history: [(1.0, 2.0)].into(),
            ..Default::default()
        };
        let cpu = ChartHold::new(&m, Kind::Cpu);
        let net = ChartHold::new(&m, Kind::Net);
        assert!(cpu.net.is_empty());
        assert_eq!(net.net, m.net_history);
        assert!(net.cpu.is_empty());
        m.samples += 2;
        m.cpu_history.extend([0.7, 0.8]);
        let frame = cpu.frame(&m, Kind::Cpu, 1);
        assert_eq!(frame.at, 4);
        assert_eq!(frame.cpu, [0.2, 0.3, 0.7]);
        assert_eq!(cpu.cpu, [0.1, 0.2, 0.3]);
    }

    #[test]
    fn rate_peaks_and_hover_markers_leave_the_scale_readable() {
        use super::{CAPTION_DIP, Canvas, FW_NORMAL, MetricsData, Ui};
        let (mut icons, mut locks, mut frozen) = (Default::default(), Vec::new(), None);
        let none = std::collections::HashSet::new();
        let mut canvas = Canvas::new();
        let mut theme = crate::widgets::test_theme(crate::widgets::ColorMode::Accent);
        let peak = 83.2 * 1024.0 * 1024.0;
        for dpi in [96, 120, 144, 192, 288] {
            theme.scale = dpi as f32 / 96.0;
            let w = theme.s(272.0);
            canvas.resize(w, theme.s(180.0));
            for network in [false, true] {
                let mut baseline = None;
                let mut mouse = None;
                // Keep the scale fixed and move the peak from the right edge to
                // every sample, then place the hover dot just below the caption.
                for step in 0..3 {
                    let mut data = MetricsData::default();
                    let history = if network { &mut data.net_history } else { &mut data.disk_history };
                    history.resize(32, if step == 0 { (0.0, 0.0) } else { (peak, peak) });
                    history.push_back((peak, peak));
                    canvas.clear();
                    let mut ui = Ui::new(&mut canvas, &theme, w, &mut icons, &mut locks, &mut frozen, &none, &none, &[]);
                    ui.mouse = mouse;
                    ui.rates(&data, network);
                    let (_, y, _, _) = ui.charts[0];
                    let fh = ui.c.measure_text("scale", ui.font(CAPTION_DIP, FW_NORMAL)).1;
                    let text_y = y - 1 - theme.s(3.0) - fh;
                    let pixels = ui.c.copy_region(theme.s(6.0), text_y, theme.s(110.0), fh);
                    assert!(pixels.iter().any(|&p| p != pixels[0]));
                    assert_eq!(&pixels, baseline.get_or_insert_with(|| pixels.clone()));
                    if step == 1 { mouse = Some((theme.s(18.0), y)); }
                    if step == 2 { assert!(ui.tips.iter().any(|tip| tip.ax.is_some())); }
                }
            }
        }
    }

    #[test]
    fn network_value_clicks_follow_the_selected_upload_order() {
        use super::{Action, Canvas, MetricsData, Ui};
        let m = MetricsData { net_history: [(1.0, 2.0)].into(), ..Default::default() };
        let mut c = Canvas::new();
        c.resize(328, 900);
        let mut icons = crate::procicon::IconCache::default();
        let (mut locks, mut frozen) = (Vec::new(), None);
        let none = std::collections::HashSet::new();
        for upload_first in [true, false] {
            let mut t = crate::widgets::test_theme(crate::widgets::ColorMode::Accent);
            t.net_upload_first = upload_first;
            let mut ui = Ui::new(&mut c, &t, 328, &mut icons, &mut locks, &mut frozen, &none, &none, &[]);
            ui.rates(&m, true);
            let buttons: Vec<_> = ui.hits.iter().filter_map(|hit| {
                if let Action::ToggleNetSeries(download) = hit.action { Some((hit.x, download)) } else { None }
            }).collect();
            assert_eq!(buttons.len(), 2);
            assert!(buttons[0].0 < buttons[1].0);
            assert_eq!((buttons[0].1, buttons[1].1), (!upload_first, upload_first));
        }
    }

    #[test]
    fn dark_card_details_follow_the_users_pins_and_preserve_warning_colors() {
        use super::{Canvas, Color, MetricsData, Ui, memory_rows};
        let mut canvas = Canvas::new();
        let mut t = crate::widgets::test_theme(crate::widgets::ColorMode::Accent);
        t.dim = Color::rgba(255, 255, 255, t.style.dim_alpha(false));
        let mut m = MetricsData::default();
        m.mem.pct = 0.95;
        let (mut icons, mut locks, mut frozen) = (Default::default(), Vec::new(), None);
        let none = std::collections::HashSet::new();
        let flipped = ["mem.committed".to_string(), "mem.usage".to_string()].into();
        let mut ui = Ui::new(&mut canvas, &t, 272, &mut icons, &mut locks, &mut frozen, &none, &flipped, &[]);
        memory_rows(&mut ui, &m);
        let row = |key| ui.fold.iter().find(|r| r.key == key).unwrap();
        let muted = t.text.alpha(0.55);
        assert!(muted.a < t.dim.a);
        assert_eq!(row("mem.committed").colors(&t, true), (muted, muted));
        assert_eq!(row("mem.used").colors(&t, true), (t.text, t.text));
        assert_eq!(row("mem.used").colors(&t, false), (t.dim, t.text));
        assert_eq!(row("mem.usage").colors(&t, true), (muted, t.usage(0.95, t.text)));
        let mut light = crate::widgets::test_theme(crate::widgets::ColorMode::Accent);
        light.light = true;
        assert_eq!(row("mem.committed").colors(&light, true), (light.dim, light.text));
    }

    #[test]
    fn memory_ecc_reflects_firmware_in_both_languages() {
        use super::{Canvas, MetricsData, Ui, memory_rows};
        let mut canvas = Canvas::new();
        let theme = crate::widgets::test_theme(crate::widgets::ColorMode::Accent);
        let (mut icons, mut locks, mut frozen) = (Default::default(), Vec::new(), None);
        let none = std::collections::HashSet::new();
        for (lang, yes, no) in [("en", "Yes", "No"), ("zh", "是", "否")] {
            crate::i18n::set_language(lang);
            for (mem_ecc, expected) in [(Some(true), Some(yes)), (Some(false), Some(no)), (None, None)] {
                let mut ui = Ui::new(&mut canvas, &theme, 272, &mut icons, &mut locks, &mut frozen, &none, &none, &[]);
                memory_rows(&mut ui, &MetricsData { mem_ecc, ..Default::default() });
                let ecc = ui.fold.iter().find(|r| r.key == "mem.ecc");
                assert_eq!(ecc.map(|r| (r.label.as_str(), r.value.as_str())), expected.map(|s| ("ECC", s)));
            }
        }
        crate::i18n::set_language("en");
    }

    fn network_process() -> super::ProcInfo {
        super::ProcInfo {
            pid: 0, create_time: 0, name: "浏览器-browser-with-a-long-name.exe".into(),
            cpu: 0.0, mem: 0, io: 0.0, net_rx: 1_048_576.0, net_tx: 125_000.0,
            gpu: 0.0, vram: 0, system: false,
        }
    }

    #[test]
    fn process_traffic_keeps_both_directions_and_uses_the_selected_units() {
        use super::net_proc_rates;
        let p = network_process();
        assert_eq!(net_proc_rates(Some(&p), true, true), ["↑ 1.0Mb/s", "↓ 8.4Mb/s"]);
        assert_eq!(net_proc_rates(Some(&p), false, false), ["↓ 1.0MiB/s", "↑ 122KiB/s"]);
        assert_eq!(net_proc_rates(None, true, true), ["↑ —", "↓ —"]);
    }

    #[test]
    fn wide_process_rates_fit_beside_the_icon_and_32_bit_tag() {
        use super::{Canvas, Ui, WIDTH_DIP, PAD_DIP};
        let mut p = network_process();
        p.net_tx = 125_000_000_000.0;
        p.net_rx = 1_099_511_627_775.0;
        let mut canvas = Canvas::new();
        let mut theme = crate::widgets::test_theme(crate::widgets::ColorMode::Accent);
        let (mut icons, mut locks, mut frozen) = (Default::default(), Vec::new(), None);
        let none = std::collections::HashSet::new();
        for dpi in [96, 120, 144, 192] {
            theme.scale = dpi as f32 / 96.0;
            let w = theme.s(WIDTH_DIP) - 2 * theme.s(PAD_DIP);
            canvas.resize(w, theme.s(40.0));
            for (tag, bits) in [("32-bit", true), ("32 位", false)] {
                theme.net_bits = bits;
                let mut ui = Ui::new(&mut canvas, &theme, w, &mut icons, &mut locks, &mut frozen, &none, &none, &[]);
                ui.indent = theme.s(16.0) + theme.s(12.0);
                ui.net_proc_row(&p.name, Some(tag), Some(&p));
                assert_eq!(ui.tips.len(), 1, "{dpi} DPI, {tag}, only the name should be clipped");
                assert_eq!(ui.tips[0].text, p.name);
            }
        }
    }

    #[test]
    fn process_lists_fit_before_allocating_or_drawing_rows() {
        use super::{MIN_ROWS, process_row_count};
        for dpi in [96, 120, 144, 168, 192, 240, 288] {
            let px = |dip: i32| (dpi * dip + 48) / 96;
            let row = px(16) + px(7);
            let step = px(22);
            for requested in [1, 2, 5, 8, 10, 15, 20] {
                for room in -10..=row * 21 {
                    // The previous layout repeatedly discarded overflowing rows.
                    let mut before = requested;
                    while before > MIN_ROWS && before as i32 * row > room {
                        let overflow = before as i32 * row - room;
                        before = before.saturating_sub(((overflow + step - 1) / step) as usize).max(MIN_ROWS);
                    }
                    assert_eq!(process_row_count(requested, room, row, step), before);
                }
            }
            assert_eq!(process_row_count(u32::MAX as usize, 1080, row, step), MIN_ROWS);
        }
    }

    #[test]
    fn a_pin_below_the_visible_list_does_not_hide_an_active_row() {
        use super::{Canvas, Lock, ProcMode, Ui};
        let t = crate::widgets::test_theme(crate::widgets::ColorMode::Accent);
        let mut c = Canvas::new();
        c.resize(272, 100);
        let process = network_process();
        let mut locks = vec![Lock { row: 7, snap: process.clone() }];
        let (mut icons, mut frozen) = (Default::default(), None);
        let none = std::collections::HashSet::new();
        let mut ui = Ui::new(&mut c, &t, 272, &mut icons, &mut locks, &mut frozen, &none, &none, &[]);
        ui.processes(std::slice::from_ref(&process), ProcMode::Net, 8);
        // The clipped process name has a tooltip only if its row was drawn.
        assert!(ui.tips.iter().any(|tip| tip.text == process.name));
        assert_eq!(ui.locks[0].row, 7);
    }

    #[test]
    fn process_traffic_keeps_the_graph_and_respects_the_row_limit() {
        use super::{Action, Canvas, Kind, MetricsData, NetStatus, Ui, draw_kind};
        let mut data = MetricsData {
            net_history: [(5.0, 8.0), (12.0, 7.0)].into(),
            top_n: 8, top_net: vec![network_process(); 8], ..Default::default()
        };
        let mut canvas = Canvas::new();
        canvas.resize(272, 640);
        let t = crate::widgets::test_theme(crate::widgets::ColorMode::Accent);
        let (mut icons, mut locks, mut frozen) = (Default::default(), Vec::new(), None);
        let none = std::collections::HashSet::new();
        let mut graph = None;
        let mut heights = Vec::new();
        for (status, limit) in [
            (NetStatus::Collecting, None), (NetStatus::AccessDenied, None), (NetStatus::Unavailable, None),
            (NetStatus::Ready, Some(3)), (NetStatus::Ready, None),
        ] {
            data.net_process_status = status;
            canvas.clear();
            let mut ui = Ui::new(&mut canvas, &t, 272, &mut icons, &mut locks, &mut frozen, &none, &none, &[]);
            if let Some(rows) = limit {
                ui.available_h = rows * t.s(23.0);
            }
            draw_kind(&mut ui, Kind::Net, &data);
            assert_eq!(ui.charts.len(), 1);
            assert_eq!(ui.charts[0], *graph.get_or_insert(ui.charts[0]));
            assert_eq!(ui.hits.iter().filter(|h| matches!(h.action, Action::ToggleNetSeries(_))).count(), 2);
            assert!(!ui.hits.iter().any(|h| matches!(h.action, Action::KillProc(..) | Action::LockProc(..))));
            let filters = ui.hits.iter().filter(|h| matches!(h.action, Action::ProcFilter(_))).count();
            if status == NetStatus::Ready {
                assert_eq!(filters, 2);
                heights.push(ui.y);
            } else {
                assert_eq!(filters, 0);
            }
        }
        assert_eq!(heights[1] - heights[0], 5 * t.s(23.0));
    }

    #[test]
    fn a_reused_pid_does_not_inherit_the_previous_pin() {
        use crate::metrics::processes::ProcInfo;
        let pinned = ProcInfo { pid: 42, create_time: 100, name: "demo.exe".into(), cpu: 0.0, mem: 0, io: 0.0, net_rx: 0.0, net_tx: 0.0, gpu: 0.0, vram: 0, system: false };
        let mut current = pinned.clone();
        current.cpu = 0.4;
        assert!(!super::reused_pid(&pinned, &[]));
        assert!(!super::reused_pid(&pinned, std::slice::from_ref(&current)));
        current.create_time = 101;
        assert!(super::reused_pid(&pinned, &[current]));
    }

    #[test]
    fn sample_ago() {
        assert_eq!(ago(0.2), "00:00");
        assert_eq!(ago(82.4), "01:22");
        assert_eq!(ago(3909.0), "1:05:09");
    }
    use std::collections::VecDeque;

    #[test]
    fn held_chart_window() {
        let snap: VecDeque<u32> = (1..=5).collect();
        // three samples came while held; the live history dropped its oldest ones (full)
        let live: VecDeque<u32> = (4..=8).collect();
        // all three behind: the held picture; none behind: the live one; in between it scrolls
        assert_eq!(held(&snap, &live, 3, 3), snap);
        assert_eq!(held(&snap, &live, 3, 0), live);
        assert_eq!(held(&snap, &live, 3, 1), (3..=7).collect::<VecDeque<u32>>());
        // nothing held: live as it is
        assert_eq!(held(&VecDeque::new(), &live, 3, 3), live);
    }

    #[test]
    fn chart_probe_index() {
        // 3 samples stretched over 101 px: the ends and the middle
        assert_eq!(series_index(3, 101, 0), Some(0));
        assert_eq!(series_index(3, 101, 50), Some(1));
        assert_eq!(series_index(3, 101, 100), Some(2));
        // 300 samples in 100 px: the newest 100, one per column
        assert_eq!(series_index(300, 100, 0), Some(200));
        assert_eq!(series_index(300, 100, 99), Some(299));
        assert_eq!(series_index(0, 100, 5), None);
        assert_eq!(series_index(1, 100, 70), Some(0));
    }

    fn v(k: &[&str]) -> Vec<String> {
        k.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn fold_order() {
        let keys = ["load", "clock", "fan", "fan", "idle", "uptime"];
        // nothing stored: the default order
        assert_eq!(arrange(&keys, &[]), vec![0, 1, 2, 3, 4, 5]);
        // uptime dragged to the top; the rest keep their default order after their anchors
        assert_eq!(arrange(&keys, &v(&["uptime", "load", "clock"])), vec![5, 0, 1, 2, 3, 4]);
        // the fans move together, the unlisted rows after them stay with them
        assert_eq!(arrange(&keys, &v(&["fan", "load"])), vec![2, 3, 4, 5, 0, 1]);
        // a row the stored order does not know follows the row before it by default
        assert_eq!(arrange(&["a", "new", "b"], &v(&["b", "a"])), vec![2, 0, 1]);
        // keys of rows not shown now and of the other popup keep their places
        assert_eq!(merge_order(&v(&["gpu.a", "x", "limit", "y"]), &v(&["y", "x"])), v(&["gpu.a", "y", "x", "limit"]));
        assert_eq!(merge_order(&[], &v(&["b", "a"])), v(&["b", "a"]));
        // rows at y 0, 10, 20 (height 10): dragging "a" below the middle of "c" puts it last
        let row = |key, y| super::FoldHit { key, x: 0, y, w: 100, h: 10 };
        let rows = [row("a", 0), row("b", 10), row("c", 20)];
        assert_eq!(drop_slot(&rows, "a", 27), (2, 30));
        assert_eq!(drop_slot(&rows, "c", 3), (0, 0));
        assert_eq!(drop_slot(&rows, "c", 12), (1, 10));
    }

    #[test]
    fn fahrenheit_conversion_boundaries() {
        assert_eq!(fmt_temp(0.0, true), "32 \u{00B0}F");
        assert_eq!(fmt_temp(100.0, true), "212 \u{00B0}F");
        assert_eq!(fmt_temp(-40.0, true), "-40 \u{00B0}F"); // the scales meet here
        assert_eq!(fmt_temp(37.4, true), "99 \u{00B0}F"); // rounds like the Celsius display
        assert_eq!(fmt_temp(37.6, true), "100 \u{00B0}F");
    }

    #[test]
    fn celsius_display_keeps_the_unit_letter() {
        assert_eq!(fmt_temp(38.4, false), "38 \u{00B0}C");
    }

    #[test]
    fn guidance_differences_scale_without_the_offset() {
        // differences take 9/5 only: an offset would show 32-41 here, not 0-9
        assert_eq!(fmt_delta(0.0, 5.0, true), "0-9 \u{00B0}F");
        assert_eq!(fmt_delta(5.0, 15.0, true), "9-27 \u{00B0}F");
        assert_eq!(fmt_delta(20.0, 30.0, true), "36-54 \u{00B0}F");
        assert_eq!(fmt_delta(5.0, 15.0, false), "5-15 \u{00B0}C");
    }
}
