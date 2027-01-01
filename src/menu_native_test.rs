//! Exercise the real menu loop without displaying anything on the input desktop.

use super::{Canvas, BLACK, build_menu, hidden_wndproc, i18n, menu, pcwstr, test_menu_state, wide};
use std::cell::Cell;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::StationsAndDesktops::*;
use windows::Win32::System::Threading::{GetCurrentProcess, GetCurrentThreadId, GetGuiResources, GR_GDIOBJECTS, GR_USEROBJECTS};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{Owned, PCWSTR, w};

thread_local! {
    static MEASURED: Cell<u32> = const { Cell::new(0) };
    static DRAWN: Cell<u32> = const { Cell::new(0) };
    static PREVIEW: Cell<Option<Canvas>> = const { Cell::new(None) };
}

/// Ask the menu itself to paint into a private bitmap, including the native arrows.
/// Never sample the screen, even if Windows declines to implement WM_PRINT.
unsafe fn snapshot(hwnd: HWND) -> Option<Canvas> {
    unsafe {
        let mut class = [0u16; 32];
        if GetWindowThreadProcessId(hwnd, None) != GetCurrentThreadId()
            || GetClassNameW(hwnd, &mut class) != 6 || class[..6] != *w!("#32768").as_wide()
        {
            return None;
        }
        let mut r = RECT::default();
        GetWindowRect(hwnd, &mut r).ok()?;
        let (w, h) = (r.right - r.left, r.bottom - r.top);
        if !(1..=4096).contains(&w) || !(1..=4096).contains(&h) {
            return None;
        }
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -h,
                biPlanes: 1, biBitCount: 32, biCompression: BI_RGB.0, ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let bmp = Owned::new(CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0).ok()?);
        if bits.is_null() { return None; }
        let dc = CreateCompatibleDC(None);
        if dc.is_invalid() { return None; }
        let old = SelectObject(dc, (*bmp).into());
        if !old.is_invalid() {
            let flags = PRF_ERASEBKGND | PRF_CLIENT | PRF_NONCLIENT;
            SendMessageW(hwnd, WM_PRINT, Some(WPARAM(dc.0 as usize)), Some(LPARAM(flags as isize)));
            let _ = GdiFlush();
            SelectObject(dc, old);
        }
        let _ = DeleteDC(dc);
        let pixels = std::slice::from_raw_parts_mut(bits.cast::<u32>(), (w * h) as usize);
        if old.is_invalid() || pixels.iter().all(|p| *p == pixels[0]) { return None; }
        pixels.iter_mut().for_each(|p| *p |= 0xff00_0000);
        let mut canvas = Canvas::new();
        canvas.resize(w, h);
        canvas.put_region(0, 0, w, h, pixels);
        Some(canvas)
    }
}

unsafe extern "system" fn owner(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_MEASUREITEM | WM_DRAWITEM | WM_MENUCHAR => {
                let result = hidden_wndproc(hwnd, msg, w, l);
                if result.0 != 0 {
                    if msg == WM_MEASUREITEM { MEASURED.set(MEASURED.get() + 1); }
                    if msg == WM_DRAWITEM { DRAWN.set(DRAWN.get() + 1); }
                }
                result
            }
            WM_ENTERIDLE if w.0 == MSGF_MENU as usize && DRAWN.get() > 0 => {
                hidden_wndproc(hwnd, msg, w, l);
                PREVIEW.set(snapshot(HWND(l.0 as _)));
                let _ = EndMenu();
                LRESULT(0)
            }
            WM_TIMER if w.0 == 1 => {
                let _ = EndMenu();
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, w, l),
        }
    }
}

fn exercise() {
    unsafe {
        let instance = HINSTANCE(GetModuleHandleW(None).unwrap().0);
        let class = w!("WinstatsNativeMenuTest");
        let wc = WNDCLASSW { hInstance: instance, lpfnWndProc: Some(owner), lpszClassName: class, ..Default::default() };
        assert_ne!(RegisterClassW(&wc), 0);
        let hwnd = CreateWindowExW(WS_EX_TOOLWINDOW, class, PCWSTR::null(), WS_POPUP, 0, 0, 1, 1, None, None, Some(instance), None).unwrap();
        let mut st = test_menu_state();
        st.hidden = hwnd;
        let mut baseline = None;
        for i in 0..12 {
            let lang = if i % 2 == 0 { "en" } else { "zh" };
            let mixed = matches!(i, 6 | 7);
            st.light = (i % 2 == 0) != mixed;
            st.dpi = if mixed { 120 } else { 96 };
            st.npu_ok = !mixed;
            st.cfg.widgets = if mixed {
                ["cpu_bars", "mem", "disk", "net"].map(String::from).to_vec()
            } else {
                crate::config::Config::default().widgets
            };
            st.cfg.language = lang.into();
            i18n::set_language(lang);
            MEASURED.set(0);
            DRAWN.set(0);
            let mut tree = build_menu(&st);
            let panel = match (i / 2) % 3 {
                0 if mixed => "modules",
                0 => "root",
                1 => {
                    tree.preview_panel(menu::Icon::Gear);
                    "settings"
                }
                _ => {
                    tree.preview_panel(menu::Icon::Gear);
                    tree.preview_panel(menu::Icon::Accent);
                    "colors"
                }
            };
            assert_ne!(SetTimer(Some(hwnd), 1, 600, None), 0);
            let cmd = menu::track(hwnd, tree, POINT { x: 20, y: 20 }, TPM_LEFTALIGN, |_| false, |_| {}, || None);
            KillTimer(Some(hwnd), 1).unwrap();
            assert_eq!(cmd, 0);
            assert!(MEASURED.get() > 0 && DRAWN.get() > 0, "missing owner-draw notifications");
            if let Some(image) = PREVIEW.take() {
                if i < 8 {
                    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target/previews");
                    std::fs::create_dir_all(&dir).unwrap();
                    image.save_bmp(&dir.join(format!("menu_{panel}_{lang}.bmp")), BLACK).unwrap();
                }
            } else if i < 8 {
                eprintln!("No native {lang} preview returned by WM_PRINT");
            }
            let process = GetCurrentProcess();
            let counts = (GetGuiResources(process, GR_GDIOBJECTS), GetGuiResources(process, GR_USEROBJECTS));
            println!("{panel} {lang} measured {}, drawn {}, GDI/USER {counts:?}", MEASURED.get(), DRAWN.get());
            if i >= 1 { assert_eq!(counts, *baseline.get_or_insert(counts)); }
        }
        DestroyWindow(hwnd).unwrap();
        UnregisterClassW(class, Some(instance)).unwrap();
    }
}

#[test]
#[ignore = "Windows private desktop, run alone to measure process-wide GUI resources"]
fn native_menu_on_private_desktop() {
    // CloseDesktop must run after the dedicated thread has exited. No switch right
    // is requested and no input or foreground manipulation is used.
    let worker = std::thread::spawn(|| unsafe {
        let id = GetCurrentThreadId();
        let previous = GetThreadDesktop(id).ok()?;
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_nanos();
        let name = wide(&format!("winstats-test-{}-{stamp}", std::process::id()));
        let access = DESKTOP_CREATEWINDOW.0 | DESKTOP_CREATEMENU.0 | DESKTOP_HOOKCONTROL.0 | DESKTOP_READOBJECTS.0 | DESKTOP_WRITEOBJECTS.0;
        let desk = CreateDesktopW(pcwstr(&name), PCWSTR::null(), None, Default::default(), access, None).ok()?;
        let isolated = desk != previous && SetThreadDesktop(desk).is_ok() && GetThreadDesktop(id).ok() == Some(desk);
        Some((desk.0 as usize, isolated.then(|| std::panic::catch_unwind(exercise))))
    });
    let result = worker.join().unwrap().and_then(|(desk, result)| {
        unsafe { CloseDesktop(HDESK(desk as _)).unwrap() };
        result
    });
    match result {
        None => eprintln!("SKIPPED: could not isolate the menu on a private Windows desktop"),
        Some(Err(e)) => std::panic::resume_unwind(e),
        Some(Ok(())) => {}
    }
}
