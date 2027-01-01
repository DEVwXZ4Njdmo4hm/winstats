//! Win32 owns the menu windows, navigation and input. Only the rows are custom drawn.
//! A one-based item index links the native tree to data owned by a single tracking session.

#[path = "menu_icons.rs"]
mod icons;
pub use icons::Icon;

use crate::canvas::{Canvas, Color, FontSpec, FW_NORMAL, FW_SEMIBOLD};
use crate::util::wide;
use std::cell::RefCell;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
use windows::Win32::UI::Controls::{DRAWITEMSTRUCT, MEASUREITEMSTRUCT, ODS_DISABLED, ODS_GRAYED, ODS_SELECTED, ODT_MENU};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, Owned, PWSTR};

#[derive(Default)]
pub struct Items(Vec<Item>);

pub struct Item {
    id: usize,
    text: String,
    sub: Option<Items>,
    checked: bool,
    enabled: bool,
    /// A top-level module with at least one active taskbar widget.
    monitoring: bool,
    icon: Option<Icon>,
    color: Option<Color>,
}

impl Items {
    pub fn item(&mut self, id: usize, title: &str, checked: bool) -> &mut Item {
        self.0.push(Item { id, text: title.to_owned(), sub: None, checked, enabled: true, monitoring: false, icon: None, color: None });
        self.0.last_mut().unwrap()
    }

    pub fn submenu(&mut self, title: &str, items: Items) -> &mut Item {
        let item = self.item(0, title, false);
        item.sub = Some(items);
        item
    }

    pub fn separator(&mut self) {
        self.item(0, "", false).enabled(false);
    }
}

impl Item {
    pub fn icon(&mut self, icon: Icon) -> &mut Self {
        self.icon = Some(icon);
        self
    }

    pub fn swatch(&mut self, color: Option<Color>) {
        self.color = color;
    }

    pub fn monitoring(&mut self, active: bool) -> &mut Self {
        self.monitoring = active;
        self
    }

    pub fn enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
    }

    fn state(&self) -> MENU_ITEM_STATE {
        let mut flags = if self.enabled { MFS_ENABLED } else { MFS_DISABLED };
        if self.checked {
            flags |= MFS_CHECKED;
        }
        flags
    }

    fn native_label(&self) -> Vec<u16> {
        // Keep the status readable in high contrast and for accessibility clients.
        let mut label = self.text.replace('&', "&&");
        if self.monitoring {
            label.push_str("  [ON]");
        }
        wide(&label)
    }
}

pub struct Menu {
    items: Items,
    style: Style,
}

impl Menu {
    pub fn new(items: Items, dpi: u32, light: bool, accent: Color) -> Self {
        Self { items, style: Style { dpi, light, accent } }
    }

    #[cfg(test)]
    pub fn preview_panel(&mut self, icon: Icon) {
        self.items = self.items.0.iter_mut().find(|r| r.icon == Some(icon)).and_then(|r| r.sub.take()).unwrap();
    }
}

#[derive(Clone, Copy)]
struct Style {
    dpi: u32,
    light: bool,
    accent: Color,
}

struct Row {
    parent: HMENU,
    pos: u32,
    child: HMENU,
    item: Item,
    first: bool,
    last: bool,
}

impl Row {
    fn separator(&self) -> bool {
        self.item.id == 0 && self.child.is_invalid()
    }
}

impl Style {
    const ON_WIDTH: i32 = 20;
    const ON_HEIGHT: i32 = 13;
    const ON_GAP: i32 = 8;
    const TRAILING: i32 = 38;

    fn px(self, dip: i32) -> i32 {
        (dip * self.dpi as i32 + 48) / 96
    }

    fn font(self) -> FontSpec {
        FontSpec { px: self.px(13), weight: FW_NORMAL }
    }

    fn bg(self) -> Color {
        if self.light { Color::rgb(249, 249, 249) } else { Color::rgb(44, 44, 44) }
    }

    fn foreground(self) -> Color {
        if self.light { Color::rgb(26, 26, 26) } else { Color::rgb(250, 250, 250) }
    }

    fn status_space(self, item: &Item) -> i32 {
        if item.monitoring { self.px(Self::ON_WIDTH) + self.px(Self::ON_GAP) } else { 0 }
    }

    fn paint_on(self, c: &mut Canvas, x: i32, mid: i32) {
        // Use a darker cyan on light menus.
        let color = if self.light { Color::rgb(0, 105, 113) } else { Color::rgb(60, 231, 236) };
        let (w, h) = (self.px(Self::ON_WIDTH), self.px(Self::ON_HEIGHT));
        let y = mid - h / 2;
        let stroke = self.px(1).max(1);
        c.fill_rect(x, y, w, stroke, color);
        c.fill_rect(x, y + h - stroke, w, stroke, color);
        c.fill_rect(x, y + stroke, stroke, h - 2 * stroke, color);
        c.fill_rect(x + w - stroke, y + stroke, stroke, h - 2 * stroke, color);
        let font = FontSpec { px: self.px(10), weight: FW_SEMIBOLD };
        let tw = c.measure_text("ON", font).0;
        let (ink_top, ink_h) = c.ink_bounds_y("ON", font);
        c.draw_text("ON", x + (w - tw) / 2, y + (h - ink_h) / 2 - ink_top, font, color);
    }

    fn measure(self, c: &mut Canvas, row: &Row) -> (i32, i32) {
        if row.separator() {
            return (0, self.px(9));
        }
        let (width, height) = c.measure_text(&row.item.text, self.font());
        // Keep enough room for both languages if switched while the menu stays open.
        let min = if row.item.icon.is_some() { 212 } else { 164 };
        let width = (width + self.px(84) + self.status_space(&row.item)).clamp(self.px(min), self.px(480));
        let height = self.px(30).max(height + self.px(8)) + self.px(4) * (row.first as i32 + row.last as i32);
        (width, height)
    }

    fn paint(self, c: &mut Canvas, row: &Row, hot: bool, disabled: bool) {
        let (w, h) = (c.w, c.h);
        let fg = self.foreground();
        c.fill_rect(0, 0, w, h, self.bg());
        if row.separator() {
            let pad = self.px(12);
            c.fill_rect(pad, h / 2, w - 2 * pad, 1, fg.alpha(0.13));
            return;
        }
        let top = if row.first { self.px(4) } else { 0 };
        let bottom = if row.last { h - self.px(4) } else { h };
        let mid = (top + bottom) / 2;
        let item = &row.item;
        let disabled = disabled || !item.enabled;
        if hot && !disabled {
            let inset = self.px(4);
            c.fill_round_rect(inset, top + 1, w - inset * 2, bottom - top - 2,
                self.px(4) as f32, fg.alpha(if self.light { 0.055 } else { 0.075 }));
        }
        let ink = if disabled { fg.alpha(0.42) } else { fg };
        let size = self.px(16);
        let center = self.px(21);
        if let Some(icon) = item.icon {
            icon.draw(c, center - size / 2, mid - size / 2, size, ink);
        } else if let Some(color) = item.color {
            let x = center - size / 2;
            let y = mid - size / 2;
            let r = self.px(4) as f32;
            c.fill_round_rect(x, y, size, size, r, color);
            c.stroke_round_rect_r(x, y, size, size, r, fg.alpha(0.24));
        }
        let x = self.px(39);
        let font = self.font();
        let label = &item.text;
        let line = c.measure_text(label, font).1;
        let max_w = (w - x - self.px(Self::TRAILING) - self.status_space(item)).max(1);
        let (label_w, _) = c.draw_text_clipped(label, x, mid - line / 2, max_w, font, ink);
        if item.monitoring && !disabled {
            self.paint_on(c, x + label_w + self.px(Self::ON_GAP), mid);
        }
        if !row.child.is_invalid() {
            let d = self.dpi as f32 / 96.0;
            let (x, y) = ((w - center) as f32, mid as f32);
            let col = ink.alpha(0.82);
            c.draw_line(x - 2.0 * d, y - 4.0 * d, x + 2.0 * d, y, d * 1.4, col);
            c.draw_line(x + 2.0 * d, y, x - 2.0 * d, y + 4.0 * d, d * 1.4, col);
        } else if item.checked {
            let cx = if item.color.is_some() || item.icon.is_some() { w - center } else { center };
            let d = self.dpi as f32 / 96.0;
            let (x, y) = (cx as f32, mid as f32);
            let col = if disabled { ink } else { self.accent };
            c.draw_line(x - 5.5 * d, y, x - 1.5 * d, y + 4.0 * d, 1.8 * d, col);
            c.draw_line(x - 1.5 * d, y + 4.0 * d, x + 5.5 * d, y - 4.0 * d, 1.8 * d, col);
        }
    }
}

fn high_contrast() -> bool {
    let mut hc = HIGHCONTRASTW { cbSize: size_of::<HIGHCONTRASTW>() as u32, ..Default::default() };
    unsafe {
        SystemParametersInfoW(SPI_GETHIGHCONTRAST, hc.cbSize, Some((&raw mut hc).cast()), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0)).is_err()
            || hc.dwFlags.contains(HCF_HIGHCONTRASTON)
    }
}

fn brush(color: Color) -> Owned<HBRUSH> {
    let rgb = u32::from_le_bytes([color.r, color.g, color.b, 0]);
    unsafe { Owned::new(CreateSolidBrush(COLORREF(rgb))) }
}

fn background(menu: HMENU, brush: HBRUSH) -> windows::core::Result<()> {
    let info = MENUINFO {
        cbSize: size_of::<MENUINFO>() as u32,
        fMask: MIM_STYLE | MIM_BACKGROUND | MIM_APPLYTOSUBMENUS,
        dwStyle: MNS_NOCHECK, hbrBack: brush,
        ..Default::default()
    };
    unsafe { SetMenuInfo(menu, &info) }
}

/// The root owns all attached submenus and must be released before its background brush.
pub struct Native {
    root: Owned<HMENU>,
    back: Option<Owned<HBRUSH>>,
    style: Style,
    rows: Vec<Row>,
    canvas: Canvas,
}

impl Native {
    pub fn root(&self) -> HMENU {
        *self.root
    }

    pub fn new(menu: Menu, custom: bool) -> windows::core::Result<Self> {
        let mut rows = Vec::new();
        let back = custom.then(|| brush(menu.style.bg()));
        let root = Self::attach(menu.items, &mut rows, custom)?;
        if let Some(b) = &back {
            background(*root, **b)?;
        }
        Ok(Self { root, back, style: menu.style, rows, canvas: Canvas::new() })
    }

    fn attach(items: Items, rows: &mut Vec<Row>, custom: bool) -> windows::core::Result<Owned<HMENU>> {
        let menu = unsafe { Owned::new(CreatePopupMenu()?) };
        let count = items.0.len();
        for (i, mut item) in items.0.into_iter().enumerate() {
            let sub = item.sub.take().map(|list| Self::attach(list, rows, custom)).transpose()?;
            let mut title = item.native_label();
            let child = sub.as_deref().copied().unwrap_or_default();
            let separator = sub.is_none() && item.id == 0;
            let mut info = MENUITEMINFOW {
                cbSize: size_of::<MENUITEMINFOW>() as u32,
                fMask: MIIM_FTYPE | MIIM_STATE | MIIM_DATA,
                fType: if separator { MFT_SEPARATOR } else { MFT_STRING },
                fState: item.state(),
                dwItemData: rows.len() + 1,
                ..Default::default()
            };
            if !separator {
                info.fMask |= MIIM_STRING;
                info.dwTypeData = PWSTR(title.as_mut_ptr());
                if sub.is_some() {
                    info.fMask |= MIIM_SUBMENU;
                    info.hSubMenu = child;
                } else {
                    info.fMask |= MIIM_ID;
                    info.wID = item.id as u32;
                }
            }
            if custom {
                info.fType |= MFT_OWNERDRAW;
            }
            unsafe { InsertMenuItemW(*menu, i as u32, true, &info)?; }
            if let Some(sub) = sub {
                let _ = Owned::into_raw(sub);
            }
            rows.push(Row { parent: *menu, pos: i as u32, child, item, first: i == 0, last: i + 1 == count });
        }
        Ok(menu)
    }

    fn index(&self, data: usize) -> Option<usize> {
        data.checked_sub(1).filter(|&i| i < self.rows.len())
    }

    fn measure(&mut self, m: &mut MEASUREITEMSTRUCT) -> Option<LRESULT> {
        let i = self.index(m.itemData)?;
        let (w, h) = self.style.measure(&mut self.canvas, &self.rows[i]);
        m.itemWidth = w as u32;
        m.itemHeight = h as u32;
        Some(LRESULT(1))
    }

    fn draw(&mut self, d: &DRAWITEMSTRUCT) -> Option<LRESULT> {
        let row = &self.rows[self.index(d.itemData)?];
        if d.hwndItem.0 != row.parent.0 || d.hDC.is_invalid() {
            return None;
        }
        let r = d.rcItem;
        let (w, h) = (r.right - r.left, r.bottom - r.top);
        if w <= 0 || h <= 0 {
            return None;
        }
        self.canvas.resize(w, h);
        let selected = d.itemState.0 & ODS_SELECTED.0 != 0;
        let disabled = d.itemState.0 & (ODS_DISABLED.0 | ODS_GRAYED.0) != 0;
        self.style.paint(&mut self.canvas, row, selected, disabled);
        self.canvas.paint_dc_at(d.hDC, r.left, r.top);
        if !row.child.is_invalid() {
            // USER32 overlays a black triangle after WM_DRAWITEM. Protect just the
            // arrow strip of this item, leaving the rest of the menu DC untouched.
            unsafe { ExcludeClipRect(d.hDC, r.right - self.style.px(32), r.top, r.right, r.bottom); }
        }
        Some(LRESULT(1))
    }

    /// Owner-drawn menus need their own first-letter navigation. Repeated matches
    /// cycle from the highlighted row, a unique match opens the item.
    fn key(&self, parent: HMENU, key: char) -> Option<LRESULT> {
        let mut current = None;
        let mut matches = Vec::new();
        for row in self.rows.iter().filter(|r| r.parent == parent) {
            let state = unsafe { GetMenuState(parent, row.pos, MF_BYPOSITION) };
            if state != u32::MAX && state & MF_HILITE.0 != 0 {
                current = Some(row.pos);
            }
            if row.item.enabled && row.item.text.starts_with(|c: char| c.eq_ignore_ascii_case(&key)) {
                matches.push(row.pos);
            }
        }
        let &first = matches.first()?;
        let pos = current.and_then(|cur| matches.iter().copied().find(|&p| p > cur)).unwrap_or(first);
        let action = if matches.len() == 1 { MNC_EXECUTE } else { MNC_SELECT };
        Some(LRESULT(((action << 16) | pos) as isize))
    }

    /// Keep the open handles and highlight. Match leaves by command even when
    /// toggling a vertical chart changes the position of its Stretch entry.
    fn refresh(&mut self, menu: Menu) -> Vec<Change> {
        let mut changes = Vec::new();
        if self.style.light != menu.style.light && self.back.is_some() {
            let b = brush(menu.style.bg());
            if !b.is_invalid() && background(self.root(), *b).is_ok() {
                self.back = Some(b);
            }
        }
        self.style = menu.style;
        self.sync(self.root(), menu.items, &mut changes);
        changes
    }

    fn sync(&mut self, parent: HMENU, items: Items, changes: &mut Vec<Change>) {
        let mut sub_index = 0;
        for mut item in items.0 {
            let sub = item.sub.take();
            let mut level = self.rows.iter_mut().filter(|r| r.parent == parent);
            let row = if sub.is_some() {
                sub_index += 1;
                level.filter(|r| !r.child.is_invalid()).nth(sub_index - 1)
            } else if item.id != 0 {
                level.find(|r| r.item.id == item.id)
            } else {
                continue;
            };
            let Some(row) = row else { continue };
            let changed = row.item.text != item.text || row.item.monitoring != item.monitoring;
            if changed || row.item.state() != item.state() {
                changes.push(Change { parent, pos: row.pos, state: item.state(), text: changed.then(|| item.native_label()) });
            }
            row.item = item;
            if let Some(sub) = sub {
                let child = row.child;
                self.sync(child, sub, changes);
            }
        }
    }
}

struct Change {
    parent: HMENU,
    pos: u32,
    state: MENU_ITEM_STATE,
    text: Option<Vec<u16>>,
}

impl Change {
    fn apply(mut self) {
        let hilite = unsafe { GetMenuState(self.parent, self.pos, MF_BYPOSITION) } & MF_HILITE.0;
        let mut info = MENUITEMINFOW {
            cbSize: size_of::<MENUITEMINFOW>() as u32,
            fMask: MIIM_STATE,
            fState: MENU_ITEM_STATE(self.state.0 | hilite),
            ..Default::default()
        };
        if let Some(text) = &mut self.text {
            info.fMask |= MIIM_STRING;
            info.dwTypeData = PWSTR(text.as_mut_ptr());
        }
        let _ = unsafe { SetMenuItemInfoW(self.parent, self.pos, true, &info) };
    }
}

#[derive(Clone, Copy)]
pub struct Actions {
    pub is_strip: fn(HWND) -> bool,
    pub sticky: fn(u32) -> bool,
    pub apply: fn(u32),
    pub rebuild: fn() -> Option<Menu>,
}

#[derive(Clone, Copy, Default)]
enum OnRelease {
    #[default]
    Pass,
    Consume,
    Dismiss,
}

struct Track {
    owner: HWND,
    native: Native,
    actions: Actions,
    release: [OnRelease; 2],
    last_popup: HWND,
}

thread_local! {
    static TRACK: RefCell<Option<Track>> = const { RefCell::new(None) };
}

/// Only the active menu's owner receives these Win32 drawing notifications.
/// The system owns the message structures and the DC for the duration of this call.
pub unsafe fn message(owner: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
    // At this point the actual system-owned popup has an HWND. Let DWM decide
    // whether the current Windows 11 desktop supports rounded menu corners.
    if msg == WM_ENTERIDLE && wp.0 == MSGF_MENU as usize && crate::util::is_windows11() {
        use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND};
        let popup = HWND(lp.0 as _);
        let apply = TRACK.with(|cell| {
            let Ok(mut slot) = cell.try_borrow_mut() else { return false };
            let Some(t) = slot.as_mut() else { return false };
            if t.owner != owner || t.native.back.is_none() || t.last_popup == popup || !is_menu_window(popup) {
                return false;
            }
            t.last_popup = popup;
            true
        });
        if apply {
            let corners = DWMWCP_ROUND;
            let _ = unsafe { DwmSetWindowAttribute(popup, DWMWA_WINDOW_CORNER_PREFERENCE, (&raw const corners).cast(), size_of_val(&corners) as u32) };
        }
        return None;
    }
    TRACK.with(|cell| {
        let mut slot = cell.try_borrow_mut().ok()?;
        let track = slot.as_mut()?;
        if owner != track.owner || track.native.back.is_none() || lp.0 == 0 {
            return None;
        }
        let native = &mut track.native;
        match msg {
            WM_MEASUREITEM if wp.0 == 0 => {
                let m = unsafe { &mut *(lp.0 as *mut MEASUREITEMSTRUCT) };
                if m.CtlType != ODT_MENU { return None }
                native.measure(m)
            }
            WM_DRAWITEM if wp.0 == 0 => {
                let d = unsafe { &*(lp.0 as *const DRAWITEMSTRUCT) };
                if d.CtlType != ODT_MENU { return None }
                native.draw(d)
            }
            WM_MENUCHAR => native.key(HMENU(lp.0 as *mut _), char::from_u32((wp.0 & 0xffff) as u32)?),
            _ => None,
        }
    })
}

/// Keep toggles open while preserving Windows' mouse capture, submenus and keyboard handling.
pub unsafe fn track(owner: HWND, menu: Menu, pt: POINT, align: TRACK_POPUP_MENU_FLAGS, actions: Actions) -> u32 {
    if TRACK.with_borrow(Option::is_some) {
        return 0;
    }
    let Ok(native) = Native::new(menu, !high_contrast()) else { return 0 };
    let root = native.root();
    TRACK.set(Some(Track { owner, native, actions, release: Default::default(), last_popup: HWND::default() }));
    let hook = unsafe { SetWindowsHookExW(WH_MSGFILTER, Some(hook_proc), None, GetCurrentThreadId()) }.ok();
    let r = unsafe { TrackPopupMenu(root, TPM_RETURNCMD | TPM_RIGHTBUTTON | align, pt.x, pt.y, None, owner, None) };
    if let Some(h) = hook {
        let _ = unsafe { UnhookWindowsHookEx(h) };
    }
    drop(TRACK.take());
    r.0 as u32
}

unsafe extern "system" fn hook_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == MSGF_MENU as i32 && lparam.0 != 0 {
        let msg = unsafe { &*(lparam.0 as *const MSG) };
        if unsafe { menu_click(msg) } {
            return LRESULT(1);
        }
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

fn is_menu_window(hwnd: HWND) -> bool {
    if hwnd.is_invalid() || unsafe { GetWindowThreadProcessId(hwnd, None) } != unsafe { GetCurrentThreadId() } {
        return false;
    }
    let mut cls = [0u16; 16];
    let n = unsafe { GetClassNameW(hwnd, &mut cls) } as usize;
    n == 6 && cls[..n] == [b'#' as u16, b'3' as u16, b'2' as u16, b'7' as u16, b'6' as u16, b'8' as u16]
}

/// Consume both halves of a right click on the strip inside the menu loop.
/// Otherwise Windows dismisses on press and the strip reopens on release.
unsafe fn menu_click(msg: &MSG) -> bool {
    let button = match msg.message {
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK | WM_LBUTTONUP => 0,
        WM_RBUTTONDOWN | WM_RBUTTONDBLCLK | WM_RBUTTONUP => 1,
        _ => return false,
    };
    // Buttons may overlap. Only take this button's action, also retiring a
    // missed release when a fresh press arrives.
    let Some((owner, actions, release)) = TRACK.with(|cell| {
        let mut slot = cell.try_borrow_mut().ok()?;
        let t = slot.as_mut()?;
        Some((t.owner, t.actions, std::mem::take(&mut t.release[button])))
    }) else { return false };
    if matches!(msg.message, WM_LBUTTONUP | WM_RBUTTONUP) {
        return match release {
            OnRelease::Pass => false,
            OnRelease::Consume => true,
            OnRelease::Dismiss => {
                // EndMenu can reenter the owner. No TRACK borrow may outlive this point.
                let _ = unsafe { EndMenu() };
                true
            }
        };
    }
    let arm = |action| TRACK.with_borrow_mut(|slot| {
        let Some(t) = slot else { return false };
        t.release[button] = action;
        true
    });
    let pt = msg.pt;
    let hwnd = unsafe { WindowFromPoint(pt) };
    if button == 1 && !hwnd.is_invalid() && (actions.is_strip)(hwnd) {
        return arm(OnRelease::Dismiss);
    }
    if !is_menu_window(hwnd) {
        return false;
    }
    let hmenu = HMENU(unsafe { SendMessageW(hwnd, MN_GETHMENU, None, None) }.0 as *mut _);
    if hmenu.is_invalid() || !TRACK.with_borrow(|slot| {
        slot.as_ref().is_some_and(|t| t.native.rows.iter().any(|r| r.parent == hmenu))
    }) {
        return false;
    }
    let idx = unsafe { MenuItemFromPoint(Some(owner), hmenu, pt) };
    if idx < 0 {
        return false;
    }
    let id = unsafe { GetMenuItemID(hmenu, idx) };
    if id == u32::MAX || id == 0 || !(actions.sticky)(id) {
        return false;
    }
    let state = unsafe { GetMenuState(hmenu, idx as u32, MF_BYPOSITION) };
    if state == u32::MAX || state & (MF_GRAYED.0 | MF_DISABLED.0) != 0 || !arm(OnRelease::Consume) {
        return false;
    }
    (actions.apply)(id);
    if let Some(fresh) = (actions.rebuild)() {
        // A state change can synchronously ask us to paint. Release the track borrow first.
        let changes = TRACK.with_borrow_mut(|slot| slot.as_mut().map(|t| t.native.refresh(fresh)));
        for change in changes.into_iter().flatten() {
            change.apply();
        }
        unsafe {
            let _ = EnumThreadWindows(GetCurrentThreadId(), Some(redraw_menu_window), LPARAM(0));
        }
    }
    true
}

unsafe extern "system" fn redraw_menu_window(hwnd: HWND, _: LPARAM) -> BOOL {
    if is_menu_window(hwnd) {
        unsafe {
            let _ = RedrawWindow(Some(hwnd), None, None, RDW_INVALIDATE | RDW_ERASE | RDW_UPDATENOW);
        }
    }
    TRUE
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{build_menu, i18n, test_menu_state, MENU_LABELS, MENU_LANG_BASE, MENU_NET_UPLOAD_FIRST, MENU_TASKMGR};

    #[test]
    fn styled_menus_preserve_commands_after_sticky_changes() {
        let mut st = test_menu_state();
        st.light = true;
        i18n::set_language("en");
        let mut native = Native::new(build_menu(&st), true).unwrap();
        let root = native.root();
        let count = native.rows.len();
        let settings = native.rows.iter().find(|r| r.item.icon == Some(Icon::Gear)).unwrap().child;
        let languages = native.rows.iter().find(|r| r.item.icon == Some(Icon::Language)).unwrap().child;
        let first = native.rows.iter().find(|r| r.item.id == MENU_TASKMGR).unwrap().pos;
        assert_eq!(native.key(root, 't').unwrap().0 as u32, MNC_EXECUTE << 16 | first);
        assert!(native.key(settings, 'a').is_some_and(|r| r.0 as u32 >> 16 == MNC_SELECT));
        assert!(native.key(settings, 'z').is_none());
        for i in 0..12 {
            st.light = i % 2 != 0;
            st.cfg.labels = !st.cfg.labels;
            st.cfg.net_upload_first = !st.cfg.net_upload_first;
            st.cfg.language = if st.light { "en" } else { "zh" }.into();
            i18n::set_language(&st.cfg.language);
            for change in native.refresh(build_menu(&st)) {
                change.apply();
            }
            assert_eq!(native.rows.len(), count);
            assert_eq!(native.root(), root);
            assert!(unsafe { IsMenu(languages) }.as_bool());
            assert_eq!(native.style.light, st.light);
            for (id, checked) in [(MENU_LABELS, st.cfg.labels), (MENU_NET_UPLOAD_FIRST, st.cfg.net_upload_first),
                (MENU_LANG_BASE, st.light), (MENU_LANG_BASE + 1, !st.light)]
            {
                let state = unsafe { GetMenuState(root, id as u32, MF_BYCOMMAND) };
                assert_ne!(state, u32::MAX);
                assert_eq!(state & MF_CHECKED.0 != 0, checked);
            }
            let lang = native.rows.iter().find(|r| r.child == languages).unwrap();
            assert_eq!(lang.item.text, i18n::t("menu.language"));
            assert!(lang.last && lang.parent == settings);
            let mut info = MENUITEMINFOW { cbSize: size_of::<MENUITEMINFOW>() as u32, fMask: MIIM_FTYPE | MIIM_DATA, ..Default::default() };
            unsafe { GetMenuItemInfoW(settings, lang.pos, true, &mut info).unwrap(); }
            assert_ne!(info.fType.0 & MFT_OWNERDRAW.0, 0);
            assert_eq!(native.rows[info.dwItemData - 1].child, languages);
        }
        drop(native);
        assert!(!unsafe { IsMenu(root) }.as_bool());
        assert!(!unsafe { IsMenu(languages) }.as_bool());
    }

    #[test]
    fn monitoring_status_tracks_the_last_active_widget() {
        i18n::set_language("en");
        let mut st = test_menu_state();
        st.cfg.widgets = vec!["cpu_bars".into(), "cpu_line".into(), "gpu".into()];
        st.gpu_ok = false;
        let mut native = Native::new(build_menu(&st), false).unwrap();
        let root = native.root();
        let cpu = native.rows.iter().find(|r| r.parent == root && r.item.icon == Some(Icon::Cpu)).unwrap().pos;
        for expected in [true, true, false, true] {
            for change in native.refresh(build_menu(&st)) {
                change.apply();
            }
            assert_eq!(native.rows.iter().filter(|r| r.item.monitoring).count(), usize::from(expected));
            let mut buf = [0u16; 64];
            let n = unsafe { GetMenuStringW(root, cpu, Some(&mut buf), MF_BYPOSITION) };
            assert_eq!(String::from_utf16_lossy(&buf[..n as usize]), if expected { "CPU  [ON]" } else { "CPU" });
            if st.cfg.widgets.len() > 1 {
                st.cfg.widgets.remove(0);
            } else {
                st.cfg.widgets.push("cpu_mini".into());
            }
        }
    }

    #[test]
    fn menu_rows_fit_both_languages_and_dpi_settings() {
        let mut st = test_menu_state();
        st.gpu_ok = false;
        for (code, light) in [("en", true), ("zh", false)] {
            i18n::set_language(code);
            st.light = light;
            for dpi in [96, 120, 144, 168, 192, 240, 288] {
                st.dpi = dpi;
                let mut native = Native::new(build_menu(&st), true).unwrap();
                let style = native.style;
                for row in &native.rows {
                    let c = &mut native.canvas;
                    let (w, h) = style.measure(c, row);
                    if row.separator() {
                        assert!(h > 0 && h < style.px(16));
                        continue;
                    }
                    let (text_w, text_h) = c.measure_text(&row.item.text, style.font());
                    let room = w - style.px(39) - style.px(Style::TRAILING) - style.status_space(&row.item);
                    assert!(text_w <= room && text_h <= h, "{}", row.item.text);
                    c.resize(w, h);
                    style.paint(c, row, true, false);
                    if row.item.monitoring {
                        let x = style.px(39) + text_w + style.px(Style::ON_GAP);
                        let mid = (h + if row.first { style.px(4) } else { 0 }) / 2;
                        let pixels = c.copy_region(x - 1, mid, 2, 1);
                        assert_ne!(pixels[0], pixels[1], "missing ON border after {}", row.item.text);
                    }
                }
            }
        }
    }
}
