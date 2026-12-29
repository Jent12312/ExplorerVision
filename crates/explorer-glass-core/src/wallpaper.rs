use std::collections::HashMap;
use std::ffi::c_void;
use std::path::{Path, PathBuf};

use windows::core::{w, PCWSTR, PWSTR};
use windows::Foundation::Numerics::Matrix3x2;
use windows::Win32::Foundation::{BOOL, COLORREF, GENERIC_READ, HWND, LPARAM, RECT};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT, D2D_RECT_F, D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    ID2D1Bitmap, ID2D1BitmapBrush1, D2D1_ANTIALIAS_MODE_ALIASED, D2D1_BITMAP_BRUSH_PROPERTIES1,
    D2D1_BITMAP_OPTIONS_NONE, D2D1_BITMAP_PROPERTIES1, D2D1_BRUSH_PROPERTIES,
    D2D1_EXTEND_MODE_WRAP, D2D1_INTERPOLATION_MODE_LINEAR,
};
use windows::Win32::Graphics::DirectComposition::IDCompositionSurface;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM,
};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, GetSysColor, COLOR_DESKTOP, HDC, HMONITOR, MONITORINFO,
};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICImagingFactory,
    WICBitmapDitherTypeNone, WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ, REG_VALUE_TYPE,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Shell::{
    DesktopWallpaper, IDesktopWallpaper, DESKTOP_WALLPAPER_POSITION, DWPOS_CENTER, DWPOS_FILL,
    DWPOS_FIT, DWPOS_SPAN, DWPOS_STRETCH, DWPOS_TILE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, FindWindowExW, FindWindowW, GetWindowRect, GetWindowThreadProcessId,
    IsWindow, IsWindowVisible, SystemParametersInfoW, MONITORINFOF_PRIMARY, SPI_GETDESKWALLPAPER,
    SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
};

use crate::graphics::{GlassError, GlassGraphicsContext};

const MAX_WALLPAPER_DIM: u32 = 8192;
const MAX_DECODE_DIM: u32 = 16384;

#[derive(Clone)]
pub struct CachedWallpaper {
    pub surface: IDCompositionSurface,
    pub virtual_rect: RECT,
    pub surface_size: (u32, u32),
    pub has_image: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WallpaperPosition {
    Center,
    Tile,
    Stretch,
    Fit,
    Fill,
    Span,
}

impl From<DESKTOP_WALLPAPER_POSITION> for WallpaperPosition {
    fn from(pos: DESKTOP_WALLPAPER_POSITION) -> Self {
        match pos {
            DWPOS_CENTER => Self::Center,
            DWPOS_TILE => Self::Tile,
            DWPOS_STRETCH => Self::Stretch,
            DWPOS_FIT => Self::Fit,
            DWPOS_FILL => Self::Fill,
            DWPOS_SPAN => Self::Span,
            _ => Self::Fill,
        }
    }
}

/// Computes the GPU surface dimensions for the virtual desktop wallpaper, capping the longest side at `MAX_WALLPAPER_DIM`
/// while preserving aspect ratio.
pub fn compute_wallpaper_surface_size(vw: i32, vh: i32) -> (u32, u32) {
    let w = vw.max(1) as u32;
    let h = vh.max(1) as u32;
    let max_side = w.max(h);
    if max_side <= MAX_WALLPAPER_DIM {
        return (w, h);
    }
    let scale = (MAX_WALLPAPER_DIM as f64) / (max_side as f64);
    let sw = ((w as f64) * scale).round().max(1.0) as u32;
    let sh = ((h as f64) * scale).round().max(1.0) as u32;
    (sw, sh)
}

/// Computes `(src_rect, dst_rect)` for drawing a wallpaper bitmap of `(img_w, img_h)` into `dest`
/// under the given `WallpaperPosition`. Returns `None` for `Tile`, which uses a wrap-tiled brush.
pub fn compute_wallpaper_draw_rects(
    img_w: f32,
    img_h: f32,
    dest: D2D_RECT_F,
    pos: WallpaperPosition,
    surf_scale_x: f32,
    surf_scale_y: f32,
) -> Option<(D2D_RECT_F, D2D_RECT_F)> {
    if img_w <= 0.0 || img_h <= 0.0 {
        return None;
    }
    let dw = (dest.right - dest.left).max(1.0);
    let dh = (dest.bottom - dest.top).max(1.0);

    match pos {
        WallpaperPosition::Tile => None,
        WallpaperPosition::Stretch => Some((
            D2D_RECT_F {
                left: 0.0,
                top: 0.0,
                right: img_w,
                bottom: img_h,
            },
            dest,
        )),
        WallpaperPosition::Fill | WallpaperPosition::Span => {
            let scale = (dw / img_w).max(dh / img_h);
            let src_w = (dw / scale).min(img_w);
            let src_h = (dh / scale).min(img_h);
            let sx0 = ((img_w - src_w) * 0.5).max(0.0);
            let sy0 = ((img_h - src_h) * 0.5).max(0.0);
            Some((
                D2D_RECT_F {
                    left: sx0,
                    top: sy0,
                    right: sx0 + src_w,
                    bottom: sy0 + src_h,
                },
                dest,
            ))
        }
        WallpaperPosition::Fit => {
            let scale = (dw / img_w).min(dh / img_h);
            let fit_w = img_w * scale;
            let fit_h = img_h * scale;
            let dx0 = dest.left + (dw - fit_w) * 0.5;
            let dy0 = dest.top + (dh - fit_h) * 0.5;
            Some((
                D2D_RECT_F {
                    left: 0.0,
                    top: 0.0,
                    right: img_w,
                    bottom: img_h,
                },
                D2D_RECT_F {
                    left: dx0,
                    top: dy0,
                    right: dx0 + fit_w,
                    bottom: dy0 + fit_h,
                },
            ))
        }
        WallpaperPosition::Center => {
            let scaled_w = img_w * surf_scale_x.max(0.01);
            let scaled_h = img_h * surf_scale_y.max(0.01);
            let vis_w = scaled_w.min(dw);
            let vis_h = scaled_h.min(dh);
            let src_w = (vis_w / surf_scale_x.max(0.01)).min(img_w);
            let src_h = (vis_h / surf_scale_y.max(0.01)).min(img_h);
            let sx0 = ((img_w - src_w) * 0.5).max(0.0);
            let sy0 = ((img_h - src_h) * 0.5).max(0.0);
            let dx0 = dest.left + (dw - vis_w) * 0.5;
            let dy0 = dest.top + (dh - vis_h) * 0.5;
            Some((
                D2D_RECT_F {
                    left: sx0,
                    top: sy0,
                    right: sx0 + src_w,
                    bottom: sy0 + src_h,
                },
                D2D_RECT_F {
                    left: dx0,
                    top: dy0,
                    right: dx0 + vis_w,
                    bottom: dy0 + vis_h,
                },
            ))
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LiveWallpaperHost {
    pub hwnd: HWND,
    pub rect: RECT,
}

struct ComInitGuard(bool);

impl ComInitGuard {
    fn enter_sta() -> Self {
        // SAFETY: Initializing STA COM on the current thread for `IDesktopWallpaper` and WIC.
        // `S_OK`/`S_FALSE` require a paired `CoUninitialize`; `RPC_E_CHANGED_MODE` means COM is already initialized as MTA.
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        Self(hr.is_ok())
    }
}

impl Drop for ComInitGuard {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: Paired with a successful `CoInitializeEx` on this thread.
            unsafe {
                CoUninitialize();
            }
        }
    }
}

struct CoTaskPwstr(PWSTR);

impl CoTaskPwstr {
    fn to_string_nonempty(&self) -> Option<String> {
        if self.0.is_null() {
            return None;
        }
        // SAFETY: `self.0` is a valid null-terminated UTF-16 string allocated by COM `CoTaskMemAlloc`.
        let s = unsafe { self.0.to_string().ok()? };
        let trimmed = s.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    }
}

impl Drop for CoTaskPwstr {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: Freeing COM-allocated string via `CoTaskMemFree`.
            unsafe {
                CoTaskMemFree(Some(self.0.0 as *const c_void));
            }
            self.0 = PWSTR::null();
        }
    }
}

fn colorref_to_d2d(cr: COLORREF) -> D2D1_COLOR_F {
    let raw = cr.0;
    let r = (raw & 0xFF) as f32 / 255.0;
    let g = ((raw >> 8) & 0xFF) as f32 / 255.0;
    let b = ((raw >> 16) & 0xFF) as f32 / 255.0;
    D2D1_COLOR_F { r, g, b, a: 1.0 }
}

struct DesktopWallpaperLayout {
    bg_color: D2D1_COLOR_F,
    position: WallpaperPosition,
    monitors: Vec<(RECT, Option<PathBuf>)>,
}

fn fallback_wallpaper_path() -> Option<PathBuf> {
    let mut buf = [0u16; 1024];
    // SAFETY: Querying current user desktop wallpaper file path via `SystemParametersInfoW(SPI_GETDESKWALLPAPER)`.
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETDESKWALLPAPER,
            buf.len() as u32,
            Some(buf.as_mut_ptr() as *mut c_void),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
        .is_ok()
    };
    if ok {
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let s = String::from_utf16_lossy(&buf[..len]);
        let trimmed = s.trim();
        if !trimmed.is_empty() {
            let p = PathBuf::from(trimmed);
            if p.is_file() {
                return Some(p);
            }
        }
    }

    if let Some(appdata) = std::env::var_os("APPDATA") {
        let transcoded = PathBuf::from(appdata)
            .join("Microsoft")
            .join("Windows")
            .join("Themes")
            .join("TranscodedWallpaper");
        if transcoded.is_file() {
            return Some(transcoded);
        }
    }
    None
}

unsafe extern "system" fn enum_display_monitor_rects_proc(
    hmon: HMONITOR,
    _hdc: HDC,
    _lprc: *mut RECT,
    lparam: LPARAM,
) -> BOOL {
    // SAFETY: `lparam` points to a valid `Vec<RECT>` for the synchronous `EnumDisplayMonitors` call.
    let rects = unsafe { &mut *(lparam.0 as *mut Vec<RECT>) };
    let mut mi = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: `hmon` is a valid monitor handle and `mi.cbSize` is initialized.
    if unsafe { GetMonitorInfoW(hmon, &mut mi).as_bool() } {
        let rc = mi.rcMonitor;
        if rc.right > rc.left && rc.bottom > rc.top {
            rects.push(rc);
        }
    }
    BOOL(1)
}

fn enumerate_active_monitor_rects() -> Vec<RECT> {
    let _dpi = crate::geometry::DpiContextGuard::enter_pm_v2();
    let mut rects: Vec<RECT> = Vec::new();
    // SAFETY: `enum_display_monitor_rects_proc` and `rects` remain valid during `EnumDisplayMonitors`.
    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(enum_display_monitor_rects_proc),
            LPARAM(&mut rects as *mut Vec<RECT> as isize),
        );
    }
    rects
}

fn read_registry_str_value(hkey: HKEY, name: PCWSTR) -> Option<String> {
    let mut buf = [0u16; 64];
    let mut size = (buf.len() * 2) as u32;
    // SAFETY: Querying a small null-terminated UTF-16 string value from an open registry key.
    let ok = unsafe {
        RegQueryValueExW(
            hkey,
            name,
            None,
            None,
            Some(buf.as_mut_ptr() as *mut u8),
            Some(&mut size),
        )
        .is_ok()
    };
    if !ok || size < 2 {
        return None;
    }
    let u16_len = (size as usize / 2).min(buf.len());
    let len = buf[..u16_len].iter().position(|&c| c == 0).unwrap_or(u16_len);
    Some(String::from_utf16_lossy(&buf[..len]))
}

/// Reads the configured Windows wallpaper positioning mode from `HKCU\Control Panel\Desktop`.
pub fn parse_registry_wallpaper_position(style: &str, tile: &str) -> WallpaperPosition {
    match style.trim() {
        "0" => {
            if tile.trim() == "1" {
                WallpaperPosition::Tile
            } else {
                WallpaperPosition::Center
            }
        }
        "2" => WallpaperPosition::Stretch,
        "6" => WallpaperPosition::Fit,
        "10" => WallpaperPosition::Fill,
        "22" => WallpaperPosition::Span,
        _ => WallpaperPosition::Fill,
    }
}

fn read_registry_wallpaper_position() -> WallpaperPosition {
    let mut hkey = HKEY::default();
    // SAFETY: Opening `HKCU\Control Panel\Desktop` read-only to read `WallpaperStyle` / `TileWallpaper`.
    let opened = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            windows::core::w!("Control Panel\\Desktop"),
            0,
            KEY_READ,
            &mut hkey,
        )
        .is_ok()
    };
    if !opened {
        return WallpaperPosition::Fill;
    }
    let style = read_registry_str_value(hkey, windows::core::w!("WallpaperStyle"))
        .unwrap_or_else(|| "10".to_string());
    let tile = read_registry_str_value(hkey, windows::core::w!("TileWallpaper"))
        .unwrap_or_else(|| "0".to_string());
    // SAFETY: `hkey` was opened successfully by `RegOpenKeyExW`.
    unsafe {
        let _ = RegCloseKey(hkey);
    }
    parse_registry_wallpaper_position(&style, &tile)
}

fn deduplicate_monitor_rects(rects: Vec<RECT>) -> Vec<RECT> {
    let mut out: Vec<RECT> = Vec::with_capacity(rects.len());
    for rc in rects {
        if rc.right <= rc.left || rc.bottom <= rc.top {
            continue;
        }
        if !out.contains(&rc) {
            out.push(rc);
        }
    }
    out
}

fn rect_overlap_area(a: RECT, b: RECT) -> i64 {
    let ix0 = a.left.max(b.left) as i64;
    let iy0 = a.top.max(b.top) as i64;
    let ix1 = a.right.min(b.right) as i64;
    let iy1 = a.bottom.min(b.bottom) as i64;
    if ix1 > ix0 && iy1 > iy0 {
        (ix1 - ix0) * (iy1 - iy0)
    } else {
        0
    }
}

fn parse_cached_image_dims(path: &Path) -> Option<(i32, i32)> {
    let fname = path.file_name()?.to_string_lossy();
    let lower = fname.to_ascii_lowercase();
    let rest = lower.strip_prefix("cachedimage_")?;
    let mut parts = rest.split('_');
    let w = parts.next()?.parse::<i32>().ok()?;
    let h = parts.next()?.parse::<i32>().ok()?;
    if w > 0 && h > 0 {
        Some((w, h))
    } else {
        None
    }
}

fn list_windows_cached_wallpapers() -> Vec<PathBuf> {
    let Some(appdata) = std::env::var_os("APPDATA") else {
        return Vec::new();
    };
    let dir = PathBuf::from(appdata)
        .join("Microsoft")
        .join("Windows")
        .join("Themes")
        .join("CachedFiles");
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .filter_map(|e| e.ok().map(|de| de.path()))
        .filter(|p| p.is_file())
        .collect();
    files.sort();
    files
}

/// Decodes a Windows `HKCU\Control Panel\Desktop\TranscodedImageCache*` binary blob into its UTF-16LE file path.
pub fn decode_transcoded_image_cache_blob(blob: &[u8]) -> Option<PathBuf> {
    const PATH_OFFSET: usize = 24;
    if blob.len() <= PATH_OFFSET + 2 {
        return None;
    }
    let tail = &blob[PATH_OFFSET..];
    let mut u16s = Vec::with_capacity(tail.len() / 2);
    for chunk in tail.as_chunks::<2>().0 {
        let code = u16::from_le_bytes([chunk[0], chunk[1]]);
        if code == 0 {
            break;
        }
        u16s.push(code);
    }
    if u16s.is_empty() {
        return None;
    }
    let s = String::from_utf16_lossy(&u16s);
    let trimmed = s.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(PathBuf::from(trimmed))
    }
}

fn read_transcoded_image_cache_paths() -> Vec<PathBuf> {
    let mut hkey = HKEY::default();
    // SAFETY: Opening `HKCU\Control Panel\Desktop` read-only for `TranscodedImageCache_*` blobs.
    let opened = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            w!("Control Panel\\Desktop"),
            0,
            KEY_READ,
            &mut hkey,
        )
        .is_ok()
    };
    if !opened {
        return Vec::new();
    }
    let mut out = Vec::new();
    for idx in 0..8u32 {
        let name_wide: Vec<u16> = format!("TranscodedImageCache_{idx:03}\0")
            .encode_utf16()
            .collect();
        let mut reg_type = REG_VALUE_TYPE(0);
        let mut size = 0u32;
        // SAFETY: Querying byte length of binary registry value from an open key.
        let ok = unsafe {
            RegQueryValueExW(
                hkey,
                PCWSTR(name_wide.as_ptr()),
                None,
                Some(&mut reg_type),
                None,
                Some(&mut size),
            )
            .is_ok()
        };
        if !ok || size == 0 || size > 65_536 {
            continue;
        }
        let mut buf = vec![0u8; size as usize];
        // SAFETY: Reading binary registry value into appropriately sized `buf`.
        let ok = unsafe {
            RegQueryValueExW(
                hkey,
                PCWSTR(name_wide.as_ptr()),
                None,
                Some(&mut reg_type),
                Some(buf.as_mut_ptr()),
                Some(&mut size),
            )
            .is_ok()
        };
        if ok {
            if let Some(p) = decode_transcoded_image_cache_blob(&buf[..(size as usize).min(buf.len())]) {
                if p.is_file() {
                    out.push(p);
                }
            }
        }
    }
    // SAFETY: Closing key opened by `RegOpenKeyExW`.
    unsafe {
        let _ = RegCloseKey(hkey);
    }
    out
}

/// Resolves the best matching Windows `CachedImage_<W>_<H>_POS*.jpg` file for a monitor rect.
pub fn resolve_cached_wallpaper_for_rect(mon_rc: RECT, cached_files: &[PathBuf]) -> Option<PathBuf> {
    let mw = (mon_rc.right - mon_rc.left).max(1);
    let mh = (mon_rc.bottom - mon_rc.top).max(1);

    // 1. Exact resolution match first.
    if let Some(exact) = cached_files
        .iter()
        .find(|p| parse_cached_image_dims(p) == Some((mw, mh)))
    {
        return Some(exact.clone());
    }

    // 2. Closest aspect ratio, tie-broken by smallest pixel dimension delta.
    let target_aspect = (mw as f64) / (mh as f64);
    cached_files
        .iter()
        .filter_map(|p| {
            let (w, h) = parse_cached_image_dims(p)?;
            let aspect_diff = (((w as f64) / (h as f64)) - target_aspect).abs();
            let dim_delta = (w - mw).abs() + (h - mh).abs();
            Some((aspect_diff, dim_delta, p))
        })
        .min_by(|a, b| {
            a.0.total_cmp(&b.0)
                .then_with(|| a.1.cmp(&b.1))
        })
        .map(|(_, _, p)| p.clone())
}

fn match_monitor_paths_with_fallbacks(
    active_rects: &[RECT],
    com_monitors: &[(RECT, Option<PathBuf>)],
    cached_files: &[PathBuf],
    transcoded_paths: &[PathBuf],
    default_path: Option<&PathBuf>,
) -> Vec<(RECT, Option<PathBuf>)> {
    active_rects
        .iter()
        .enumerate()
        .map(|(idx, &arc)| {
            // Exact rect match first, then highest overlap area, then per-monitor cached/transcoded fallback.
            let exact = com_monitors
                .iter()
                .find(|(rc, _)| *rc == arc)
                .and_then(|(_, p)| p.clone());
            let path = exact
                .or_else(|| {
                    com_monitors
                        .iter()
                        .filter_map(|(rc, p)| {
                            let area = rect_overlap_area(arc, *rc);
                            (area > 0 && p.is_some()).then_some((area, p.clone()))
                        })
                        .max_by_key(|(area, _)| *area)
                        .and_then(|(_, p)| p)
                })
                .or_else(|| resolve_cached_wallpaper_for_rect(arc, cached_files))
                .or_else(|| transcoded_paths.get(idx).cloned())
                .or_else(|| default_path.cloned());
            (arc, path)
        })
        .collect()
}

#[cfg(test)]
fn match_monitor_paths(
    active_rects: &[RECT],
    com_monitors: &[(RECT, Option<PathBuf>)],
    default_path: Option<&PathBuf>,
) -> Vec<(RECT, Option<PathBuf>)> {
    match_monitor_paths_with_fallbacks(active_rects, com_monitors, &[], &[], default_path)
}

struct LiveChildScan {
    explorer_pid: u32,
    found_foreign_visible: bool,
}

unsafe extern "system" fn enum_live_wallpaper_child_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    // SAFETY: `lparam` points to a valid `LiveChildScan` for the synchronous `EnumChildWindows` call.
    let state = unsafe { &mut *(lparam.0 as *mut LiveChildScan) };
    // SAFETY: Checking visibility and owning PID of child windows inside a candidate `WorkerW`.
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() {
            return BOOL(1);
        }
        let mut child_pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut child_pid));
        if child_pid != 0 && child_pid != state.explorer_pid {
            let mut rc = RECT::default();
            if GetWindowRect(hwnd, &mut rc).is_ok()
                && (rc.right - rc.left) >= 320
                && (rc.bottom - rc.top) >= 240
            {
                state.found_foreign_visible = true;
                return BOOL(0);
            }
        }
    }
    BOOL(1)
}

/// Detects all active third-party live wallpaper `WorkerW` hosts (e.g., Wallpaper Engine,
/// Lively Wallpaper) that sit behind desktop icons and own a visible child window from a
/// non-Explorer process. Supports both spanning single-`WorkerW` and per-monitor multi-`WorkerW`
/// engines, sorted largest area first.
pub fn find_live_wallpaper_workerws() -> Vec<LiveWallpaperHost> {
    let _dpi = crate::geometry::DpiContextGuard::enter_pm_v2();
    // SAFETY: Enumerating top-level `WorkerW` windows and checking child ownership under PMv2.
    unsafe {
        let progman = FindWindowW(w!("Progman"), None).unwrap_or_default();
        let mut explorer_pid = 0u32;
        if !progman.0.is_null() {
            GetWindowThreadProcessId(progman, Some(&mut explorer_pid));
        }
        if explorer_pid == 0 {
            explorer_pid = std::process::id();
        }

        let mut hosts: Vec<(i64, LiveWallpaperHost)> = Vec::new();
        let mut cur = HWND::default();
        for _ in 0..128 {
            let Ok(next) = FindWindowExW(None, cur, w!("WorkerW"), None) else {
                break;
            };
            if next.0.is_null() {
                break;
            }
            cur = next;
            if !IsWindow(next).as_bool() || !IsWindowVisible(next).as_bool() {
                continue;
            }
            // Skip the WorkerW hosting SHELLDLL_DefView (desktop icons layer).
            if FindWindowExW(next, None, w!("SHELLDLL_DefView"), None)
                .ok()
                .is_some_and(|h| !h.0.is_null())
            {
                continue;
            }
            let mut rc = RECT::default();
            if GetWindowRect(next, &mut rc).is_err() {
                continue;
            }
            let w = (rc.right - rc.left) as i64;
            let h = (rc.bottom - rc.top) as i64;
            if w < 320 || h < 240 {
                continue;
            }
            let mut scan = LiveChildScan {
                explorer_pid,
                found_foreign_visible: false,
            };
            let _ = EnumChildWindows(
                next,
                Some(enum_live_wallpaper_child_proc),
                LPARAM(&mut scan as *mut LiveChildScan as isize),
            );
            if scan.found_foreign_visible {
                hosts.push((w * h, LiveWallpaperHost { hwnd: next, rect: rc }));
            }
        }
        hosts.sort_by_key(|a| std::cmp::Reverse(a.0));
        hosts.into_iter().map(|(_, host)| host).collect()
    }
}

/// Detects the primary/largest active third-party live wallpaper `WorkerW` host.
pub fn find_live_wallpaper_workerw() -> Option<LiveWallpaperHost> {
    find_live_wallpaper_workerws().into_iter().next()
}

unsafe extern "system" fn enum_monitor_diag_proc(
    hmon: HMONITOR,
    _hdc: HDC,
    _lprc: *mut RECT,
    lparam: LPARAM,
) -> BOOL {
    // SAFETY: `lparam` points to a valid `Vec<String>` during `EnumDisplayMonitors`.
    let lines = unsafe { &mut *(lparam.0 as *mut Vec<String>) };
    let mut mi = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: Querying monitor bounds and per-monitor DPI for diagnostic logging.
    unsafe {
        if GetMonitorInfoW(hmon, &mut mi).as_bool() {
            let mut dpi_x = 96u32;
            let mut dpi_y = 96u32;
            let _ = GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y);
            let primary = (mi.dwFlags & MONITORINFOF_PRIMARY) != 0;
            let rc = mi.rcMonitor;
            lines.push(format!(
                "  monitor rect=({},{})..({},{}) {}x{} dpi={}x{} primary={}",
                rc.left,
                rc.top,
                rc.right,
                rc.bottom,
                rc.right - rc.left,
                rc.bottom - rc.top,
                dpi_x,
                dpi_y,
                primary
            ));
        }
    }
    BOOL(1)
}

/// Collects multi-monitor display, `IDesktopWallpaper`, cached-files, and live `WorkerW` diagnostics.
pub fn collect_wallpaper_diag_lines(virtual_rect: RECT) -> Vec<String> {
    let _dpi = crate::geometry::DpiContextGuard::enter_pm_v2();
    let _com = ComInitGuard::enter_sta();
    let mut lines = Vec::new();
    lines.push(format!(
        "virtual_rect=({},{})..({},{}) {}x{}",
        virtual_rect.left,
        virtual_rect.top,
        virtual_rect.right,
        virtual_rect.bottom,
        virtual_rect.right - virtual_rect.left,
        virtual_rect.bottom - virtual_rect.top
    ));
    // SAFETY: Synchronous monitor enumeration passing stack `Vec<String>`.
    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(enum_monitor_diag_proc),
            LPARAM(&mut lines as *mut Vec<String> as isize),
        );
    }
    let reg_pos = read_registry_wallpaper_position();
    lines.push(format!("registry_wallpaper_position={reg_pos:?}"));

    // SAFETY: Querying `IDesktopWallpaper` COM diagnostics inside STA guard.
    unsafe {
        match CoCreateInstance::<_, IDesktopWallpaper>(&DesktopWallpaper, None, CLSCTX_ALL) {
            Ok(wp) => {
                let pos = wp.GetPosition().map(WallpaperPosition::from).ok();
                let count = wp.GetMonitorDevicePathCount().unwrap_or(0);
                lines.push(format!(
                    "IDesktopWallpaper: ok pos={pos:?} monitor_count={count}"
                ));
                for idx in 0..count {
                    let Ok(mon_id) = wp.GetMonitorDevicePathAt(idx) else {
                        continue;
                    };
                    let _mon_guard = CoTaskPwstr(mon_id);
                    let rc = wp.GetMonitorRECT(PCWSTR(mon_id.0)).ok();
                    let raw_path = wp
                        .GetWallpaper(PCWSTR(mon_id.0))
                        .ok()
                        .and_then(|p| CoTaskPwstr(p).to_string_nonempty());
                    let exists = raw_path
                        .as_deref()
                        .is_some_and(|s| Path::new(s).is_file());
                    lines.push(format!(
                        "  com_mon[{idx}] rect={rc:?} exists={exists} path={raw_path:?}"
                    ));
                }
            }
            Err(err) => {
                lines.push(format!("IDesktopWallpaper: err=0x{:08X} ({err})", err.code().0 as u32));
            }
        }
    }

    let cached = list_windows_cached_wallpapers();
    lines.push(format!("cached_files_count={}", cached.len()));
    for p in cached.iter().take(8) {
        if let Some(name) = p.file_name() {
            lines.push(format!("  cached_file={}", name.to_string_lossy()));
        }
    }
    let transcoded = read_transcoded_image_cache_paths();
    lines.push(format!("transcoded_cache_paths_count={}", transcoded.len()));
    for p in transcoded.iter().take(8) {
        lines.push(format!("  transcoded_path={}", p.display()));
    }
    let live_hosts = find_live_wallpaper_workerws();
    if live_hosts.is_empty() {
        lines.push("live_wallpaper_workerw=none".to_string());
    } else {
        lines.push(format!("live_wallpaper_workerw_count={}", live_hosts.len()));
        for (i, live) in live_hosts.iter().enumerate() {
            lines.push(format!(
                "  live_wallpaper_workerw[{i}]=0x{:X} rect=({},{})..({},{})",
                live.hwnd.0 as usize, live.rect.left, live.rect.top, live.rect.right, live.rect.bottom
            ));
        }
    }
    lines
}

fn query_desktop_wallpaper_layout(virtual_rect: RECT) -> DesktopWallpaperLayout {
    let _dpi = crate::geometry::DpiContextGuard::enter_pm_v2();
    let _com = ComInitGuard::enter_sta();
    // SAFETY: Querying system desktop background color via `GetSysColor(COLOR_DESKTOP)`.
    let fallback_bg = colorref_to_d2d(COLORREF(unsafe { GetSysColor(COLOR_DESKTOP) }));
    let reg_pos = read_registry_wallpaper_position();
    let active_rects = deduplicate_monitor_rects(enumerate_active_monitor_rects());
    let cached_files = list_windows_cached_wallpapers();
    let transcoded_paths = read_transcoded_image_cache_paths();

    // SAFETY: Querying Windows `IDesktopWallpaper` COM interface for per-monitor wallpaper paths and rects.
    let com_layout = unsafe {
        CoCreateInstance::<_, IDesktopWallpaper>(&DesktopWallpaper, None, CLSCTX_ALL)
            .ok()
            .and_then(|wp| {
                let bg = wp.GetBackgroundColor().map(colorref_to_d2d).unwrap_or(fallback_bg);
                let pos = wp
                    .GetPosition()
                    .map(WallpaperPosition::from)
                    .unwrap_or(reg_pos);
                let count = wp.GetMonitorDevicePathCount().ok()?;
                let mut monitors = Vec::with_capacity(count as usize);
                for idx in 0..count {
                    let Ok(mon_id) = wp.GetMonitorDevicePathAt(idx) else {
                        continue;
                    };
                    let _mon_guard = CoTaskPwstr(mon_id);
                    let Ok(rc) = wp.GetMonitorRECT(PCWSTR(mon_id.0)) else {
                        continue;
                    };
                    if rc.right <= rc.left || rc.bottom <= rc.top {
                        continue;
                    }
                    let path_opt = wp.GetWallpaper(PCWSTR(mon_id.0)).ok().and_then(|p| {
                        let guard = CoTaskPwstr(p);
                        guard.to_string_nonempty().map(PathBuf::from).filter(|pb| pb.is_file())
                    });
                    monitors.push((rc, path_opt));
                }
                if monitors.is_empty() {
                    return None;
                }
                Some((bg, pos, monitors))
            })
    };

    if let Some((bg, pos, com_monitors)) = com_layout {
        let default_path = com_monitors
            .iter()
            .find_map(|(_, p)| p.clone())
            .or_else(fallback_wallpaper_path);
        if pos == WallpaperPosition::Span {
            return DesktopWallpaperLayout {
                bg_color: bg,
                position: WallpaperPosition::Span,
                monitors: vec![(virtual_rect, default_path)],
            };
        }
        let monitors = if active_rects.is_empty() {
            com_monitors
                .into_iter()
                .enumerate()
                .map(|(idx, (rc, p))| {
                    let resolved = p
                        .or_else(|| resolve_cached_wallpaper_for_rect(rc, &cached_files))
                        .or_else(|| transcoded_paths.get(idx).cloned())
                        .or_else(|| default_path.clone());
                    (rc, resolved)
                })
                .collect()
        } else {
            match_monitor_paths_with_fallbacks(
                &active_rects,
                &com_monitors,
                &cached_files,
                &transcoded_paths,
                default_path.as_ref(),
            )
        };
        return DesktopWallpaperLayout {
            bg_color: bg,
            position: pos,
            monitors,
        };
    }

    let fb = fallback_wallpaper_path();
    let monitors = if reg_pos == WallpaperPosition::Span || active_rects.is_empty() {
        vec![(virtual_rect, fb)]
    } else {
        match_monitor_paths_with_fallbacks(
            &active_rects,
            &[],
            &cached_files,
            &transcoded_paths,
            fb.as_ref(),
        )
    };

    DesktopWallpaperLayout {
        bg_color: fallback_bg,
        position: reg_pos,
        monitors,
    }
}

fn decode_image_pbgra(path: &Path) -> Option<(u32, u32, Vec<u8>)> {
    let _com = ComInitGuard::enter_sta();
    let mut wide: Vec<u16> = path.as_os_str().to_string_lossy().encode_utf16().collect();
    wide.push(0);

    // SAFETY: Decoding wallpaper image file to 32bpp premultiplied BGRA via Windows Imaging Component (WIC).
    unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        let decoder = factory
            .CreateDecoderFromFilename(
                PCWSTR(wide.as_ptr()),
                None,
                GENERIC_READ,
                WICDecodeMetadataCacheOnDemand,
            )
            .ok()?;
        let frame = decoder.GetFrame(0).ok()?;
        let converter = factory.CreateFormatConverter().ok()?;
        converter
            .Initialize(
                &frame,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )
            .ok()?;

        let mut w = 0u32;
        let mut h = 0u32;
        converter.GetSize(&mut w, &mut h).ok()?;
        if w == 0 || h == 0 || w > MAX_DECODE_DIM || h > MAX_DECODE_DIM {
            return None;
        }
        let stride = w.checked_mul(4)?;
        let len = (stride as usize).checked_mul(h as usize)?;
        let mut pixels = vec![0u8; len];
        converter.CopyPixels(std::ptr::null(), stride, &mut pixels).ok()?;
        Some((w, h, pixels))
    }
}

/// Renders the current desktop wallpaper across `virtual_rect` into an opaque `IDCompositionSurface`.
pub fn build_wallpaper_surface(
    ctx: &GlassGraphicsContext,
    virtual_rect: RECT,
) -> Result<CachedWallpaper, GlassError> {
    let vw = (virtual_rect.right - virtual_rect.left).max(1);
    let vh = (virtual_rect.bottom - virtual_rect.top).max(1);
    let (sw, sh) = compute_wallpaper_surface_size(vw, vh);
    let sx = (sw as f32) / (vw as f32);
    let sy = (sh as f32) / (vh as f32);

    let layout = query_desktop_wallpaper_layout(virtual_rect);
    let mut decoded_cache: HashMap<PathBuf, (u32, u32, Vec<u8>)> = HashMap::new();
    for (_, opt_path) in &layout.monitors {
        if let Some(path) = opt_path {
            if !decoded_cache.contains_key(path) {
                if let Some(img) = decode_image_pbgra(path) {
                    decoded_cache.insert(path.clone(), img);
                }
            }
        }
    }
    let has_image = !decoded_cache.is_empty();

    // SAFETY: Creating a DirectComposition surface sized to `(sw, sh)` for cached desktop wallpaper rendering.
    let surface = unsafe {
        ctx.desktop_device().CreateSurface(
            sw,
            sh,
            DXGI_FORMAT_B8G8R8A8_UNORM,
            DXGI_ALPHA_MODE_PREMULTIPLIED,
        )?
    };

    let bg_color = layout.bg_color;
    let position = layout.position;
    let vx = virtual_rect.left as f32;
    let vy = virtual_rect.top as f32;

    let draw_res = ctx.draw_surface(&surface, |dc| {
        // SAFETY: Inside active D2D1 `BeginDraw`/`EndDraw` transaction on `surface`.
        unsafe {
            dc.Clear(Some(&bg_color));

            let bmp_props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.0,
                dpiY: 96.0,
                bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
                ..Default::default()
            };

            for (mon_rc, opt_path) in &layout.monitors {
                let Some(path) = opt_path else {
                    continue;
                };
                let Some((img_w, img_h, pixels)) = decoded_cache.get(path) else {
                    continue;
                };

                let dst_mon = D2D_RECT_F {
                    left: ((mon_rc.left as f32) - vx) * sx,
                    top: ((mon_rc.top as f32) - vy) * sy,
                    right: ((mon_rc.right as f32) - vx) * sx,
                    bottom: ((mon_rc.bottom as f32) - vy) * sy,
                };
                if dst_mon.right <= dst_mon.left || dst_mon.bottom <= dst_mon.top {
                    continue;
                }

                let bmp1 = dc.CreateBitmap(
                    D2D_SIZE_U {
                        width: *img_w,
                        height: *img_h,
                    },
                    Some(pixels.as_ptr() as *const _),
                    (*img_w) * 4,
                    &bmp_props,
                )?;
                let bmp: ID2D1Bitmap = bmp1.into();

                dc.PushAxisAlignedClip(&dst_mon, D2D1_ANTIALIAS_MODE_ALIASED);
                if let Some((src_rc, dst_rc)) = compute_wallpaper_draw_rects(
                    *img_w as f32,
                    *img_h as f32,
                    dst_mon,
                    position,
                    sx,
                    sy,
                ) {
                    dc.DrawBitmap(
                        &bmp,
                        Some(&dst_rc),
                        1.0,
                        D2D1_INTERPOLATION_MODE_LINEAR,
                        Some(&src_rc),
                        None,
                    );
                } else {
                    let brush_props = D2D1_BITMAP_BRUSH_PROPERTIES1 {
                        extendModeX: D2D1_EXTEND_MODE_WRAP,
                        extendModeY: D2D1_EXTEND_MODE_WRAP,
                        ..Default::default()
                    };
                    let brush: ID2D1BitmapBrush1 = dc.CreateBitmapBrush(
                        &bmp,
                        Some(&brush_props),
                        Some(&D2D1_BRUSH_PROPERTIES {
                            opacity: 1.0,
                            transform: Matrix3x2 {
                                M11: sx,
                                M12: 0.0,
                                M21: 0.0,
                                M22: sy,
                                M31: dst_mon.left,
                                M32: dst_mon.top,
                            },
                        }),
                    )?;
                    dc.FillRectangle(&dst_mon, &brush);
                }
                dc.PopAxisAlignedClip();
            }
        }
        Ok(())
    });
    // Release decoded CPU pixel buffers immediately after uploading to GPU.
    drop(decoded_cache);
    draw_res?;

    Ok(CachedWallpaper {
        surface,
        virtual_rect,
        surface_size: (sw, sh),
        has_image,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_compute_wallpaper_surface_size() {
        assert_eq!(compute_wallpaper_surface_size(1920, 1080), (1920, 1080));
        assert_eq!(compute_wallpaper_surface_size(2560, 1440), (2560, 1440));
        assert_eq!(compute_wallpaper_surface_size(3840, 2160), (3840, 2160));
        assert_eq!(compute_wallpaper_surface_size(3840, 1080), (3840, 1080));
        assert_eq!(compute_wallpaper_surface_size(5120, 1440), (5120, 1440));
        assert_eq!(compute_wallpaper_surface_size(5760, 1080), (5760, 1080));
        assert_eq!(compute_wallpaper_surface_size(10240, 2560), (8192, 2048));
        assert_eq!(compute_wallpaper_surface_size(0, -10), (1, 1));
    }

    #[test]
    fn test_dual_monitor_side_by_side_no_stretch() {
        let (sw, sh) = compute_wallpaper_surface_size(3840, 1080);
        assert_eq!((sw, sh), (3840, 1080));
        let mon1 = D2D_RECT_F {
            left: 0.0,
            top: 0.0,
            right: 1920.0,
            bottom: 1080.0,
        };
        let mon2 = D2D_RECT_F {
            left: 1920.0,
            top: 0.0,
            right: 3840.0,
            bottom: 1080.0,
        };
        let (src1, dst1) =
            compute_wallpaper_draw_rects(1920.0, 1080.0, mon1, WallpaperPosition::Fill, 1.0, 1.0)
                .unwrap();
        let (src2, dst2) =
            compute_wallpaper_draw_rects(1920.0, 1080.0, mon2, WallpaperPosition::Fill, 1.0, 1.0)
                .unwrap();
        assert_eq!((src1.right - src1.left, src1.bottom - src1.top), (1920.0, 1080.0));
        assert_eq!((dst1.left, dst1.right), (0.0, 1920.0));
        assert_eq!((src2.right - src2.left, src2.bottom - src2.top), (1920.0, 1080.0));
        assert_eq!((dst2.left, dst2.right), (1920.0, 3840.0));
    }

    #[test]
    fn test_dual_monitor_negative_left_and_mixed_res() {
        let left_rc = RECT {
            left: -1920,
            top: 0,
            right: 0,
            bottom: 1080,
        };
        let right_rc = RECT {
            left: 0,
            top: 0,
            right: 1366,
            bottom: 768,
        };
        let vrect = RECT {
            left: -1920,
            top: 0,
            right: 1366,
            bottom: 1080,
        };
        let vw = vrect.right - vrect.left;
        let vh = vrect.bottom - vrect.top;
        assert_eq!(compute_wallpaper_surface_size(vw, vh), (3286, 1080));

        let vx = vrect.left as f32;
        let dst_left_x0 = (left_rc.left as f32) - vx;
        let dst_left_x1 = (left_rc.right as f32) - vx;
        let dst_right_x0 = (right_rc.left as f32) - vx;
        let dst_right_x1 = (right_rc.right as f32) - vx;
        assert_eq!((dst_left_x0, dst_left_x1), (0.0, 1920.0));
        assert_eq!((dst_right_x0, dst_right_x1), (1920.0, 3286.0));

        let p_default = PathBuf::from("default.jpg");
        let p_alt = PathBuf::from("alt.jpg");
        let matched = match_monitor_paths(
            &[left_rc, right_rc],
            &[(left_rc, Some(p_alt.clone()))],
            Some(&p_default),
        );
        assert_eq!(matched[0], (left_rc, Some(p_alt)));
        assert_eq!(matched[1], (right_rc, Some(p_default)));

        assert_eq!(parse_registry_wallpaper_position("0", "0"), WallpaperPosition::Center);
        assert_eq!(parse_registry_wallpaper_position("0", "1"), WallpaperPosition::Tile);
        assert_eq!(parse_registry_wallpaper_position("2", "0"), WallpaperPosition::Stretch);
        assert_eq!(parse_registry_wallpaper_position("6", "0"), WallpaperPosition::Fit);
        assert_eq!(parse_registry_wallpaper_position("10", "0"), WallpaperPosition::Fill);
        assert_eq!(parse_registry_wallpaper_position("22", "0"), WallpaperPosition::Span);
    }

    #[test]
    fn test_compute_wallpaper_draw_rects_all_modes() {
        let dest = D2D_RECT_F {
            left: 0.0,
            top: 0.0,
            right: 1920.0,
            bottom: 1080.0,
        };

        assert!(compute_wallpaper_draw_rects(800.0, 600.0, dest, WallpaperPosition::Tile, 1.0, 1.0).is_none());

        let (src_stretch, dst_stretch) =
            compute_wallpaper_draw_rects(800.0, 600.0, dest, WallpaperPosition::Stretch, 1.0, 1.0)
                .unwrap();
        assert_eq!((src_stretch.right, src_stretch.bottom), (800.0, 600.0));
        assert_eq!((dst_stretch.right, dst_stretch.bottom), (1920.0, 1080.0));

        // 1000x1000 square into 1920x1080 Fill: crops vertically to 1000 x 562.5 centered.
        let (src_fill, dst_fill) =
            compute_wallpaper_draw_rects(1000.0, 1000.0, dest, WallpaperPosition::Fill, 1.0, 1.0)
                .unwrap();
        assert_eq!(dst_fill.right - dst_fill.left, 1920.0);
        assert!((src_fill.left - 0.0).abs() < 0.01);
        assert!((src_fill.right - 1000.0).abs() < 0.01);
        assert!(((src_fill.bottom - src_fill.top) - 562.5).abs() < 0.1);

        // Span behaves identically to Fill.
        let (src_span, _) =
            compute_wallpaper_draw_rects(1000.0, 1000.0, dest, WallpaperPosition::Span, 1.0, 1.0)
                .unwrap();
        assert!(((src_span.bottom - src_span.top) - 562.5).abs() < 0.1);

        // 1000x1000 square into 1920x1080 Fit: 1080x1080 centered horizontally at x=420.
        let (_, dst_fit) =
            compute_wallpaper_draw_rects(1000.0, 1000.0, dest, WallpaperPosition::Fit, 1.0, 1.0)
                .unwrap();
        assert!((dst_fit.left - 420.0).abs() < 0.1);
        assert!((dst_fit.right - 1500.0).abs() < 0.1);

        // 800x600 Center at 1:1 scale into 1920x1080: centered at (560, 240).
        let (src_ctr, dst_ctr) =
            compute_wallpaper_draw_rects(800.0, 600.0, dest, WallpaperPosition::Center, 1.0, 1.0)
                .unwrap();
        assert_eq!((src_ctr.right, src_ctr.bottom), (800.0, 600.0));
        assert!((dst_ctr.left - 560.0).abs() < 0.1);
        assert!((dst_ctr.top - 240.0).abs() < 0.1);
    }

    #[test]
    fn test_resolve_cached_wallpaper_matches_monitor_resolution() {
        let cached_files = vec![
            PathBuf::from(r"C:\Themes\CachedFiles\CachedImage_1920_1080_POS4.jpg"),
            PathBuf::from(r"C:\Themes\CachedFiles\CachedImage_1366_768_POS4.jpg"),
        ];
        let mon_fhd = RECT {
            left: -1920,
            top: 0,
            right: 0,
            bottom: 1080,
        };
        let mon_hd = RECT {
            left: 0,
            top: 0,
            right: 1366,
            bottom: 768,
        };
        assert_eq!(
            resolve_cached_wallpaper_for_rect(mon_fhd, &cached_files),
            Some(cached_files[0].clone())
        );
        assert_eq!(
            resolve_cached_wallpaper_for_rect(mon_hd, &cached_files),
            Some(cached_files[1].clone())
        );
    }

    #[test]
    fn test_missing_source_path_uses_per_monitor_cached_fallback_without_span_stretch() {
        let mon1 = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        let mon2 = RECT {
            left: 1920,
            top: 0,
            right: 3286,
            bottom: 768,
        };
        let cached = vec![
            PathBuf::from(r"C:\Themes\CachedFiles\CachedImage_1920_1080_POS4.jpg"),
            PathBuf::from(r"C:\Themes\CachedFiles\CachedImage_1366_768_POS4.jpg"),
        ];
        let default_path = PathBuf::from(r"C:\Themes\TranscodedWallpaper");
        // Monitor 1 has a valid COM path; monitor 2's original file was deleted (None in com_monitors).
        let mon1_src = PathBuf::from(r"D:\Wallpapers\mon1.png");
        let matched = match_monitor_paths_with_fallbacks(
            &[mon1, mon2],
            &[(mon1, Some(mon1_src.clone())), (mon2, None)],
            &cached,
            &[],
            Some(&default_path),
        );
        assert_eq!(matched[0], (mon1, Some(mon1_src)));
        assert_eq!(matched[1], (mon2, Some(cached[1].clone())));
    }
}
