//! Icons of processes for the popup lists: the executable's shell icon (what Explorer shows),
//! converted to premultiplied BGRA once per executable and kept in a cache.

use std::collections::HashMap;
use std::rc::Rc;

use windows::core::{BOOL, Owned, PWSTR};
use windows::Win32::Graphics::Gdi::{
    DeleteObject, GetDC, GetDIBits, ReleaseDC, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS,
};
use windows::Win32::Storage::FileSystem::{GetDriveTypeW, FILE_FLAGS_AND_ATTRIBUTES};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{IsWow64Process, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION};
use windows::Win32::UI::Shell::{SHGetFileInfoW, SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON, SHGFI_SMALLICON};
use windows::Win32::UI::WindowsAndMessaging::{GetIconInfo, LoadImageW, HICON, ICONINFO, IDI_APPLICATION, IMAGE_ICON, LR_DEFAULTCOLOR};

use crate::{metrics::processes, util::pcwstr};

/// Premultiplied BGRA pixels, top-down.
#[derive(Clone)]
pub struct Image {
    pub w: i32,
    pub h: i32,
    pub px: Vec<u32>,
}

// A popup normally shows at most 20 rows. Keep room for recent lists in both
// shell icon sizes without keeping every executable ever seen by the process.
const ICONS_PER_SIZE: usize = 64;

struct CachedIcon {
    image: Option<Image>,
    last_used: u64,
}

type Instance = (u32, i64);

#[derive(Default)]
struct ProcessMeta {
    path: Option<Rc<str>>,
    wow64: bool,
    killable: Option<bool>,
}

#[derive(Default)]
pub struct IconCache {
    /// Small and large icons, including failed lookups, share paths with the PID map.
    by_path: [HashMap<Rc<str>, CachedIcon>; 2],
    access: u64,
    /// PID and creation time, as used by the popup's pins and snapshots.
    by_instance: HashMap<Instance, ProcessMeta>,
}

impl IconCache {
    fn metadata(&mut self, id: Instance) -> &mut ProcessMeta {
        self.by_instance.entry(id).or_insert_with(|| process_meta(id).unwrap_or_default())
    }

    /// The icon of the executable, read on first use. `want` is the pixel size the caller
    /// will draw at; the shell's 32 px icon is taken when the small one would be upscaled.
    pub fn get(&mut self, id: Instance, want: i32) -> Option<&Image> {
        let path = self.metadata(id).path.clone()?;
        let large = want > 16;
        let cache = &mut self.by_path[usize::from(large)];
        // Scan only on a miss at capacity. Repeated draws allocate no path strings.
        if cache.len() >= ICONS_PER_SIZE && !cache.contains_key(&path)
            && let Some((oldest, _)) = cache.iter().min_by_key(|(_, entry)| entry.last_used)
        {
            let oldest = Rc::clone(oldest);
            cache.remove(&oldest);
        }
        self.access += 1;
        let entry = cache.entry(path).or_insert_with_key(|path| CachedIcon {
            image: load_icon(path, large),
            last_used: self.access,
        });
        entry.last_used = self.access;
        entry.image.as_ref()
    }

    /// True for a 32-bit process on 64-bit Windows.
    pub fn is_32bit(&mut self, id: Instance) -> bool {
        self.metadata(id).wow64
    }

    /// True when this user may terminate the process (system and protected processes refuse
    /// a handle with PROCESS_TERMINATE, so no kill button is offered for them).
    pub fn can_kill(&mut self, id: Instance) -> bool {
        *self.metadata(id).killable.get_or_insert_with(|| processes::can_kill(id.0, id.1))
    }

    pub fn retain_instances(&mut self, alive: &[Instance]) {
        self.by_instance.retain(|id, _| alive.contains(id));
    }
}

/// Use a single short-lived query handle for both fields. Cache only the results.
fn process_meta((pid, created): Instance) -> Option<ProcessMeta> {
    // GPU counters can outlive a process. A PID alone could identify its successor.
    if pid == 0 || created <= 0 {
        return None;
    }
    unsafe {
        let h = Owned::new(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?);
        if !processes::same_instance(*h, created) {
            return None;
        }
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(*h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
        let path = (ok && len > 0).then(|| Rc::from(String::from_utf16_lossy(&buf[..len as usize])));
        let mut w = BOOL(0);
        let wow64 = IsWow64Process(*h, &mut w).is_ok() && w.as_bool();
        Some(ProcessMeta { path, wow64, killable: None })
    }
}

fn load_icon(path: &str, large: bool) -> Option<Image> {
    // Shell icon lookup can open the executable. Skip UNC paths and mapped network drives.
    let bytes = path.as_bytes();
    if bytes.get(1..3) != Some(b":\\") || !bytes[0].is_ascii_alphabetic() {
        return None;
    }
    let root = [bytes[0] as u16, b':' as u16, b'\\' as u16, 0];
    if !matches!(unsafe { GetDriveTypeW(pcwstr(&root)) }, 2 | 3 | 5 | 6) {
        return None;
    }
    let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let mut info = SHFILEINFOW::default();
        let flags = SHGFI_ICON | if large { SHGFI_LARGEICON } else { SHGFI_SMALLICON };
        let r = SHGetFileInfoW(pcwstr(&wide), FILE_FLAGS_AND_ATTRIBUTES(0), Some(&mut info), std::mem::size_of::<SHFILEINFOW>() as u32, flags);
        let hicon = info.hIcon;
        if r == 0 || hicon.is_invalid() {
            return None;
        }
        icon_to_image(Owned::new(hicon))
    }
}

/// Load the app icon embedded by winresource at the About window's current DPI.
pub fn own_icon(size: i32) -> Option<Image> {
    // LoadImageW without LR_SHARED returns a private icon, released after copying its pixels.
    unsafe {
        let module = GetModuleHandleW(None).ok()?;
        let h = LoadImageW(Some(module.into()), IDI_APPLICATION, IMAGE_ICON, size, size, LR_DEFAULTCOLOR).ok()?;
        icon_to_image(Owned::new(HICON(h.0)))
    }
}

/// Pixels of an HICON: the colour bitmap's alpha when it has one, else the 1-bit mask.
fn icon_to_image(hicon: Owned<HICON>) -> Option<Image> {
    let mut ii = ICONINFO::default();
    // SAFETY: Owned keeps the icon alive. GetIconInfo gives us independent
    // bitmaps, released together with this thread's screen DC after both reads.
    unsafe { GetIconInfo(*hicon, &mut ii) }.ok()?;
    let hdc = unsafe { GetDC(None) };
    let read = |hbm: windows::Win32::Graphics::Gdi::HBITMAP| -> Option<(i32, i32, Vec<u32>)> {
        if hdc.is_invalid() || hbm.is_invalid() {
            return None;
        }
        let mut bi = BITMAPINFO { bmiHeader: BITMAPINFOHEADER { biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32, ..Default::default() }, ..Default::default() };
        // SAFETY: request dimensions only, with no pixel buffer or colour table.
        if unsafe { GetDIBits(hdc, hbm, 0, 0, None, &mut bi, DIB_RGB_COLORS) } == 0 {
            return None;
        }
        let w = bi.bmiHeader.biWidth;
        let h = bi.bmiHeader.biHeight.abs();
        if w <= 0 || h <= 0 || w > 512 || h > 512 {
            return None;
        }
        bi.bmiHeader.biHeight = -h; // top-down
        bi.bmiHeader.biPlanes = 1;
        bi.bmiHeader.biBitCount = 32;
        bi.bmiHeader.biCompression = BI_RGB.0;
        bi.bmiHeader.biSizeImage = 0;
        let mut px = vec![0u32; (w * h) as usize];
        // SAFETY: dimensions are bounded above, and a 32-bit BI_RGB row is exactly w u32s.
        if unsafe { GetDIBits(hdc, hbm, 0, h as u32, Some(px.as_mut_ptr().cast()), &mut bi, DIB_RGB_COLORS) } == 0 {
            return None;
        }
        Some((w, h, px))
    };
    let color = read(ii.hbmColor);
    let mask = read(ii.hbmMask);
    // SAFETY: neither bitmap is selected into a DC. The copied pixels own their
    // storage, so release all handles even if either read failed.
    unsafe {
        if !hdc.is_invalid() {
            let _ = ReleaseDC(None, hdc);
        }
        for bitmap in [ii.hbmColor, ii.hbmMask] {
            if !bitmap.is_invalid() {
                let _ = DeleteObject(bitmap.into());
            }
        }
    }
    let (w, h, mut px) = color?;
    let has_alpha = px.iter().any(|p| p >> 24 != 0);
    if has_alpha {
        // straight -> premultiplied
        for p in px.iter_mut() {
            let a = *p >> 24;
            if a == 255 {
                continue;
            }
            let ch = |shift: u32| ((*p >> shift) & 0xFF) * a / 255;
            *p = a << 24 | ch(16) << 16 | ch(8) << 8 | ch(0);
        }
    } else if let Some((mw, mh, mpx)) = mask {
        // the mask's first h rows: 1 = transparent
        if mw == w && mh >= h {
            for (i, p) in px.iter_mut().enumerate() {
                let transparent = mpx[i] & 0xFF_FFFF != 0;
                *p = if transparent { 0 } else { 0xFF00_0000 | (*p & 0xFF_FFFF) };
            }
        } else {
            for p in px.iter_mut() {
                *p |= 0xFF00_0000;
            }
        }
    } else {
        for p in px.iter_mut() {
            *p |= 0xFF00_0000;
        }
    }
    Some(Image { w, h, px })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_app_icon_has_transparent_corners_and_visible_bars() {
        for size in [16, 24, 32, 64, 96, 128, 256] {
            let image = own_icon(size).expect("embedded app icon");
            assert_eq!((image.w, image.h), (size, size));
            assert_eq!(image.px[0] >> 24, 0);
            assert!(image.px.iter().any(|&p| p >> 24 == 255 && (p >> 16) & 255 > 200));
        }
    }

    #[test]
    #[ignore = "run alone to check process-wide handle counts"]
    fn metadata_queries_release_handles_on_success_and_pid_mismatch() {
        use windows::Win32::Foundation::FILETIME;
        use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessHandleCount, GetProcessTimes};
        let process = unsafe { GetCurrentProcess() };
        let [mut start, mut exit, mut kernel, mut user] = [FILETIME::default(); 4];
        unsafe { GetProcessTimes(process, &mut start, &mut exit, &mut kernel, &mut user) }.unwrap();
        let created = (i64::from(start.dwHighDateTime) << 32) | i64::from(start.dwLowDateTime);
        let pid = std::process::id();
        let handles = || {
            let mut count = 0;
            unsafe { GetProcessHandleCount(process, &mut count) }.unwrap();
            count
        };
        assert!(process_meta((pid, created)).unwrap().path.is_some());
        let before = handles();
        for _ in 0..512 {
            assert!(process_meta((pid, created)).is_some());
            assert!(process_meta((pid, created + 1)).is_none());
        }
        assert_eq!(handles(), before);
        println!("1024 metadata queries, stable process handle count {before}");
    }

    #[test]
    fn missing_process_identity_does_not_resolve_a_live_pid() {
        assert!(process_meta((std::process::id(), 0)).is_none());
    }

    #[test]
    fn a_reused_pid_does_not_inherit_cached_process_metadata() {
        let mut cache = IconCache::default();
        let previous = (42, 100);
        let current = (42, 200);
        cache.by_instance.insert(previous, ProcessMeta {
            path: Some(Rc::from("old")), wow64: true, killable: Some(true),
        });
        cache.by_instance.insert(current, ProcessMeta { killable: Some(false), ..Default::default() });
        cache.retain_instances(&[current]);
        assert!(!cache.by_instance.contains_key(&previous));
        assert!(!cache.can_kill(current));
        assert!(!cache.is_32bit(current));
        assert!(cache.get(current, 16).is_none());
    }

    #[test]
    fn icons_are_bounded_by_size_and_recent_entries_survive_pid_churn() {
        let mut cache = IconCache::default();
        let meta = |name: &str| ProcessMeta { path: Some(Rc::from(name)), ..Default::default() };
        // Synthetic names without a drive letter exercise cached misses without shell I/O.
        for pid in 0..ICONS_PER_SIZE as u32 {
            cache.by_instance.insert((pid, 1), meta(&format!("app{pid}")));
            assert!(cache.get((pid, 1), 16).is_none());
            assert!(cache.get((pid, 1), 32).is_none());
        }
        cache.by_path[0].get_mut("app0").unwrap().image = Some(Image { w: 1, h: 1, px: vec![1] });
        cache.retain_instances(&[]);
        assert!(cache.by_instance.is_empty());

        cache.by_instance.insert((10, 2), meta("app0"));
        assert_eq!(cache.get((10, 2), 16).unwrap().px, [1]);
        assert!(cache.get((10, 2), 32).is_none());
        cache.by_instance.insert((11, 2), meta("new"));
        assert!(cache.get((11, 2), 16).is_none());
        assert_eq!(cache.by_path[0].len(), ICONS_PER_SIZE);
        assert!(cache.by_path[0].contains_key("app0"));
        assert!(!cache.by_path[0].contains_key("app1"));
        assert!(cache.by_path[1].contains_key("app1"));
        assert!(!cache.by_path[1].contains_key("new"));
    }
}
