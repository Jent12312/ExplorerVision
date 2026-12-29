use std::cell::RefCell;
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use minhook::MinHook;
use windows::core::{w, HRESULT, PCSTR};
use windows::Win32::Foundation::{BOOL, HWND, LPARAM, RECT, S_OK};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, PatBlt, RedrawWindow,
    SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLACKNESS, DIB_RGB_COLORS, HBITMAP, HDC,
    HGDIOBJ, RDW_ALLCHILDREN, RDW_INVALIDATE,
};
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ,
};
use windows::Win32::UI::Controls::{DTBGOPTS, HTHEME};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetAncestor, GetClassNameW, GetDesktopWindow, GetWindowThreadProcessId,
    IsWindow, GA_PARENT,
};

use crate::explorer_hooks::live_fx_snapshot;

const ROLE_SYSTEM_LISTITEM: i32 = 34;
const ROLE_SYSTEM_OUTLINEITEM: i32 = 35;

#[repr(C)]
#[derive(Clone, Copy)]
struct BlendFunction {
    blend_op: u8,
    blend_flags: u8,
    source_constant_alpha: u8,
    alpha_format: u8,
}

type GetThemeClassFn = unsafe extern "system" fn(HTHEME, *mut u16, i32) -> HRESULT;
type AlphaBlendFn = unsafe extern "system" fn(
    HDC,
    i32,
    i32,
    i32,
    i32,
    HDC,
    i32,
    i32,
    i32,
    i32,
    BlendFunction,
) -> BOOL;

type DrawThemeBgFn =
    unsafe extern "system" fn(HTHEME, HDC, i32, i32, *const RECT, *const RECT) -> HRESULT;
type DrawThemeBgExFn =
    unsafe extern "system" fn(HTHEME, HDC, i32, i32, *const RECT, *const DTBGOPTS) -> HRESULT;

type DuiPaintBgFn = unsafe extern "C" fn(
    *mut c_void,
    HDC,
    *mut c_void,
    *const RECT,
    *const RECT,
    *const RECT,
    *const RECT,
);
type DuiIntFn = unsafe extern "C" fn(*mut c_void) -> i32;
type DuiParentFn = unsafe extern "C" fn(*mut c_void) -> *mut c_void;

static ORIG_DRAW_THEME_BG: AtomicUsize = AtomicUsize::new(0);
static ORIG_DRAW_THEME_BG_EX: AtomicUsize = AtomicUsize::new(0);
static ORIG_DUI_PAINT_BG: AtomicUsize = AtomicUsize::new(0);

static FN_GET_THEME_CLASS: AtomicUsize = AtomicUsize::new(0);
static FN_ALPHA_BLEND: AtomicUsize = AtomicUsize::new(0);
static FN_DUI_ROLE: AtomicUsize = AtomicUsize::new(0);
static FN_DUI_INDEX: AtomicUsize = AtomicUsize::new(0);
static FN_DUI_DPI: AtomicUsize = AtomicUsize::new(0);
static FN_DUI_PARENT: AtomicUsize = AtomicUsize::new(0);

static DARK_CACHE_TS_MS: AtomicU64 = AtomicU64::new(0);
static DARK_CACHE_VAL: AtomicUsize = AtomicUsize::new(1);

struct ZebraBrushSurface {
    mem_dc: HDC,
    bmp: HBITMAP,
    old_bmp: HGDIOBJ,
    pixel_ptr: *mut u32,
    last_premul_argb: u32,
}

impl Default for ZebraBrushSurface {
    fn default() -> Self {
        Self {
            mem_dc: HDC::default(),
            bmp: HBITMAP::default(),
            old_bmp: HGDIOBJ::default(),
            pixel_ptr: std::ptr::null_mut(),
            last_premul_argb: 0,
        }
    }
}

impl ZebraBrushSurface {
    unsafe fn ensure(&mut self, premul_bgra: u32) -> Option<HDC> {
        if self.mem_dc.0.is_null() {
            let dc = CreateCompatibleDC(HDC::default());
            if dc.0.is_null() {
                return None;
            }
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: 1,
                    biHeight: -1,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut c_void = std::ptr::null_mut();
            let Ok(bmp) = CreateDIBSection(dc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0) else {
                let _ = DeleteDC(dc);
                return None;
            };
            if bmp.0.is_null() || bits.is_null() {
                if !bmp.0.is_null() {
                    let _ = DeleteObject(HGDIOBJ(bmp.0));
                }
                let _ = DeleteDC(dc);
                return None;
            }
            let old = SelectObject(dc, HGDIOBJ(bmp.0));
            self.mem_dc = dc;
            self.bmp = bmp;
            self.old_bmp = old;
            self.pixel_ptr = bits as *mut u32;
        }
        if self.last_premul_argb != premul_bgra && !self.pixel_ptr.is_null() {
            *self.pixel_ptr = premul_bgra;
            self.last_premul_argb = premul_bgra;
        }
        Some(self.mem_dc)
    }
}

impl Drop for ZebraBrushSurface {
    fn drop(&mut self) {
        // SAFETY: Restoring the original bitmap and deleting the owned 1x1 DIB + memory DC.
        unsafe {
            if !self.mem_dc.0.is_null() {
                if !self.old_bmp.0.is_null() {
                    let _ = SelectObject(self.mem_dc, self.old_bmp);
                }
                if !self.bmp.0.is_null() {
                    let _ = DeleteObject(HGDIOBJ(self.bmp.0));
                }
                let _ = DeleteDC(self.mem_dc);
            }
        }
        self.mem_dc = HDC::default();
        self.bmp = HBITMAP::default();
        self.old_bmp = HGDIOBJ::default();
        self.pixel_ptr = std::ptr::null_mut();
        self.last_premul_argb = 0;
    }
}

thread_local! {
    static ZEBRA_SURFACE: RefCell<ZebraBrushSurface> = RefCell::new(ZebraBrushSurface::default());
}

pub fn release_thread_scratch() {
    ZEBRA_SURFACE.with(|cell| {
        if let Ok(mut surf) = cell.try_borrow_mut() {
            *surf = ZebraBrushSurface::default();
        }
    });
}

pub unsafe fn install_visual_hooks() {
    if let Ok(h_ux) = LoadLibraryExW(w!("uxtheme.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) {
        if let Some(p) = GetProcAddress(h_ux, PCSTR(74usize as *const u8)) {
            FN_GET_THEME_CLASS.store(p as usize, Ordering::SeqCst);
        }
    }
    if let Ok(h_msimg) = LoadLibraryExW(w!("msimg32.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) {
        if let Some(p) = GetProcAddress(h_msimg, PCSTR(c"AlphaBlend".as_ptr() as _)) {
            FN_ALPHA_BLEND.store(p as usize, Ordering::SeqCst);
        }
    }

    if let Ok(orig) = MinHook::create_hook_api(
        "uxtheme.dll",
        "DrawThemeBackground",
        draw_theme_bg_hook as _,
    ) {
        ORIG_DRAW_THEME_BG.store(orig as usize, Ordering::SeqCst);
    }
    if let Ok(orig) = MinHook::create_hook_api(
        "uxtheme.dll",
        "DrawThemeBackgroundEx",
        draw_theme_bg_ex_hook as _,
    ) {
        ORIG_DRAW_THEME_BG_EX.store(orig as usize, Ordering::SeqCst);
    }

    install_zebra_hooks();
}

unsafe fn install_zebra_hooks() {
    let Ok(h_dui) = LoadLibraryExW(w!("dui70.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) else {
        return;
    };
    let Some(paint_bg) = GetProcAddress(
        h_dui,
        PCSTR(
            c"?PaintBackground@Element@DirectUI@@QEAAXPEAUHDC__@@PEAVValue@2@AEBUtagRECT@@222@Z"
                .as_ptr() as _,
        ),
    ) else {
        return;
    };
    let Some(role_fn) = GetProcAddress(h_dui, PCSTR(c"?GetAccRole@Element@DirectUI@@QEAAHXZ".as_ptr() as _)) else {
        return;
    };
    let Some(idx_fn) = GetProcAddress(h_dui, PCSTR(c"?GetIndex@Element@DirectUI@@QEAAHXZ".as_ptr() as _)) else {
        return;
    };
    let Some(dpi_fn) = GetProcAddress(h_dui, PCSTR(c"?GetDPI@Element@DirectUI@@QEAAHXZ".as_ptr() as _)) else {
        return;
    };
    let Some(parent_fn) = GetProcAddress(
        h_dui,
        PCSTR(c"?GetParent@Element@DirectUI@@QEAAPEAV12@XZ".as_ptr() as _),
    ) else {
        return;
    };

    FN_DUI_ROLE.store(role_fn as usize, Ordering::SeqCst);
    FN_DUI_INDEX.store(idx_fn as usize, Ordering::SeqCst);
    FN_DUI_DPI.store(dpi_fn as usize, Ordering::SeqCst);
    FN_DUI_PARENT.store(parent_fn as usize, Ordering::SeqCst);

    if let Ok(orig) = MinHook::create_hook(paint_bg as _, dui_paint_background_hook as _) {
        ORIG_DUI_PAINT_BG.store(orig as usize, Ordering::SeqCst);
    }
}

fn is_windows_apps_dark() -> bool {
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let prev = DARK_CACHE_TS_MS.load(Ordering::Relaxed);
    if now_ms.saturating_sub(prev) < 2000 {
        return DARK_CACHE_VAL.load(Ordering::Relaxed) != 0;
    }

    let mut is_dark = true;
    unsafe {
        let mut hkey = HKEY::default();
        let subkey = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");
        if RegOpenKeyExW(HKEY_CURRENT_USER, subkey, 0, KEY_READ, &mut hkey).is_ok() {
            let mut val = 0u32;
            let mut size = std::mem::size_of::<u32>() as u32;
            if RegQueryValueExW(
                hkey,
                w!("AppsUseLightTheme"),
                None,
                None,
                Some(&mut val as *mut u32 as *mut u8),
                Some(&mut size),
            )
            .is_ok()
            {
                is_dark = val == 0;
            }
            let _ = RegCloseKey(hkey);
        }
    }

    DARK_CACHE_VAL.store(if is_dark { 1 } else { 0 }, Ordering::Relaxed);
    DARK_CACHE_TS_MS.store(now_ms, Ordering::Relaxed);
    is_dark
}

unsafe fn is_explorer_top_frame(hwnd: HWND) -> bool {
    if hwnd.0.is_null() || !IsWindow(hwnd).as_bool() {
        return false;
    }
    let mut pid = 0u32;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    if pid != std::process::id() {
        return false;
    }
    let parent = GetAncestor(hwnd, GA_PARENT);
    let desktop = GetDesktopWindow();
    if !parent.0.is_null() && parent != desktop {
        return false;
    }
    let mut cls = [0u16; 64];
    let len = GetClassNameW(hwnd, &mut cls);
    if len <= 0 {
        return false;
    }
    let name = String::from_utf16_lossy(&cls[..len as usize]);
    name == "CabinetWClass" || name == "ExploreWClass"
}

unsafe extern "system" fn enum_refresh_explorer_proc(hwnd: HWND, _lparam: LPARAM) -> BOOL {
    if is_explorer_top_frame(hwnd) {
        let _ = RedrawWindow(hwnd, None, None, RDW_INVALIDATE | RDW_ALLCHILDREN);
    }
    BOOL(1)
}

pub fn refresh_all_explorer_windows() {
    unsafe {
        let _ = EnumWindows(Some(enum_refresh_explorer_proc), LPARAM(0));
    }
}

#[inline]
fn utf16_eq_ascii_icase(slice: &[u16], ascii: &str) -> bool {
    let bytes = ascii.as_bytes();
    if slice.len() != bytes.len() {
        return false;
    }
    slice.iter().zip(bytes.iter()).all(|(&w, &b)| {
        let lo = if (b'A'..=b'Z').contains(&(w as u8)) && w < 128 {
            w + 32
        } else {
            w
        };
        let b_lo = b.to_ascii_lowercase() as u16;
        lo == b_lo
    })
}

fn theme_class_tail(slice: &[u16]) -> &[u16] {
    let mut start = 0usize;
    let mut i = 0usize;
    while i + 1 < slice.len() {
        if slice[i] == b':' as u16 && slice[i + 1] == b':' as u16 {
            start = i + 2;
            i += 2;
        } else {
            i += 1;
        }
    }
    &slice[start..]
}

unsafe fn should_suppress_focus_border(h_theme: HTHEME, i_part_id: i32, i_state_id: i32) -> bool {
    if i_part_id != 3 || i_state_id != 1 || !live_fx_snapshot().hide_focus_rect {
        return false;
    }
    let get_cls_addr = FN_GET_THEME_CLASS.load(Ordering::Relaxed);
    if get_cls_addr == 0 {
        return false;
    }
    let get_cls: GetThemeClassFn = std::mem::transmute(get_cls_addr);
    let mut buf = [0u16; 128];
    if get_cls(h_theme, buf.as_mut_ptr(), buf.len() as i32).is_err() {
        return false;
    }
    let nul = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    utf16_eq_ascii_icase(&buf[..nul], "ItemsView")
}

unsafe fn handle_glass_theme_bg(
    h_theme: HTHEME,
    hdc: HDC,
    i_part_id: i32,
    i_state_id: i32,
    p_rect: *const RECT,
    p_clip: *const RECT,
) -> Option<HRESULT> {
    let is_overflow = crate::tray_overflow_glass::is_dc_or_thread_under_active_overflow(hdc);
    if !is_overflow && !crate::explorer_glass::is_dc_under_active_glass(hdc) || p_rect.is_null() {
        return None;
    }

    let get_cls_addr = FN_GET_THEME_CLASS.load(Ordering::Relaxed);
    if get_cls_addr == 0 {
        return None;
    }
    let get_cls: GetThemeClassFn = std::mem::transmute(get_cls_addr);
    let mut buf = [0u16; 128];
    if get_cls(h_theme, buf.as_mut_ptr(), buf.len() as i32).is_err() {
        return None;
    }
    let nul = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let full_slice = &buf[..nul];
    let cls = theme_class_tail(full_slice);
    if is_overflow {
        if (utf16_eq_ascii_icase(cls, "TrayNotify")
            || utf16_eq_ascii_icase(cls, "TrayNotifyFlyout")
            || utf16_eq_ascii_icase(cls, "TrayNotifyHoriz")
            || utf16_eq_ascii_icase(cls, "TrayNotifyVert")
            || utf16_eq_ascii_icase(cls, "Taskbar")
            || utf16_eq_ascii_icase(cls, "Toolbar")
            || utf16_eq_ascii_icase(cls, "Flyout")
            || utf16_eq_ascii_icase(cls, "TaskBand")
            || utf16_eq_ascii_icase(cls, "Button"))
            && i_part_id <= 3
        {
            erase_rect_transparent(hdc, p_rect, p_clip);
            crate::tray_overflow_glass::record_overflow_theme();
            if i_state_id == 2 || i_state_id == 3 {
                crate::panel_glass::draw_glass_hover_fill(
                    hdc,
                    *p_rect,
                    i_state_id == 3,
                    crate::explorer_glass::cached_is_dark(),
                );
            }
            return Some(S_OK);
        }
        return None;
    }
    let areas = crate::explorer_glass::current_glass_areas();
    let is_dark = crate::explorer_glass::cached_is_dark();
    let rc = *p_rect;
    let clip_opt = (!p_clip.is_null()).then(|| *p_clip);

    let mut handled = false;

    if utf16_eq_ascii_icase(cls, "Menu") || utf16_eq_ascii_icase(cls, "Tooltip") {
        handled = false;
    } else if utf16_eq_ascii_icase(cls, "Progress") {
        if areas.address_bar {
            let hwnd = windows::Win32::Graphics::Gdi::WindowFromDC(hdc);
            let is_addr_progress = if !hwnd.0.is_null() {
                let mut buf_cls = [0u16; 64];
                let n1 = GetClassNameW(hwnd, &mut buf_cls);
                if n1 > 0 && utf16_eq_ascii_icase(&buf_cls[..n1 as usize], "msctls_progress32") {
                    true
                } else if let Ok(parent) = windows::Win32::UI::WindowsAndMessaging::GetParent(hwnd)
                {
                    let n2 = GetClassNameW(parent, &mut buf_cls);
                    n2 > 0 && utf16_eq_ascii_icase(&buf_cls[..n2 as usize], "Address Band Root")
                } else {
                    false
                }
            } else {
                false
            };
            if is_addr_progress {
                if matches!(i_part_id, 1 | 2 | 11 | 12) {
                    erase_rect_transparent(hdc, p_rect, p_clip);
                    handled = true;
                } else if matches!(i_part_id, 3..=8) {
                    erase_rect_transparent(hdc, p_rect, p_clip);
                    crate::panel_glass::draw_glass_hover_fill(hdc, rc, false, is_dark);
                    handled = true;
                }
            }
        }
    } else if utf16_eq_ascii_icase(cls, "ScrollBar") {
        if areas.scrollbars {
            let hwnd = windows::Win32::Graphics::Gdi::WindowFromDC(hdc);
            let dpi = if !hwnd.0.is_null() {
                let d = GetDpiForWindow(hwnd);
                if d == 0 { 96 } else { d }
            } else {
                96
            };
            handled = crate::scrollbar_glass::draw_glass_scrollbar_part(
                hdc, i_part_id, i_state_id, rc, clip_opt, dpi, is_dark,
            );
        }
    } else if utf16_eq_ascii_icase(cls, "Header") {
        if areas.items_view {
            if i_part_id == 0 {
                erase_rect_transparent(hdc, p_rect, p_clip);
                handled = true;
            } else if matches!(i_part_id, 1..=3) {
                erase_rect_transparent(hdc, p_rect, p_clip);
                if matches!(i_state_id, 2 | 3 | 5 | 6) {
                    let pressed = matches!(i_state_id, 3 | 6);
                    crate::panel_glass::draw_glass_hover_fill(hdc, rc, pressed, is_dark);
                }
                crate::panel_glass::draw_glass_divider(hdc, rc, true, is_dark);
                handled = true;
            }
        }
    } else if utf16_eq_ascii_icase(cls, "AddressBand") || utf16_eq_ascii_icase(cls, "SearchBox") {
        if areas.address_bar {
            if i_part_id == 0 {
                erase_rect_transparent(hdc, p_rect, p_clip);
                handled = true;
            } else if i_part_id == 1 {
                erase_rect_transparent(hdc, p_rect, p_clip);
                let focused = matches!(i_state_id, 3 | 4);
                let hovered = i_state_id == 2;
                crate::panel_glass::draw_glass_input_border(hdc, rc, focused, hovered, is_dark);
                handled = true;
            }
        }
    } else if utf16_eq_ascii_icase(cls, "ReBar")
        || utf16_eq_ascii_icase(cls, "TravelBand")
        || utf16_eq_ascii_icase(cls, "BreadcrumbBar")
    {
        if (areas.address_bar || areas.toolbar) && matches!(i_part_id, 0 | 1 | 3 | 6) {
            erase_rect_transparent(hdc, p_rect, p_clip);
            handled = true;
        }
    } else if utf16_eq_ascii_icase(cls, "Toolbar")
        || utf16_eq_ascii_icase(cls, "CommandModule")
        || utf16_eq_ascii_icase(cls, "ReadingPane")
        || utf16_eq_ascii_icase(cls, "PreviewPane")
        || utf16_eq_ascii_icase(cls, "Ribbon")
    {
        if areas.toolbar {
            if i_part_id == 5 {
                erase_rect_transparent(hdc, p_rect, p_clip);
                crate::panel_glass::draw_glass_divider(hdc, rc, true, is_dark);
                handled = true;
            } else if i_part_id == 0 || (matches!(i_part_id, 1 | 3 | 4) && i_state_id <= 1) {
                erase_rect_transparent(hdc, p_rect, p_clip);
                handled = true;
            }
        }
    } else if utf16_eq_ascii_icase(cls, "ExplorerNavPane") || utf16_eq_ascii_icase(cls, "TreeView") {
        if areas.nav_pane && (i_part_id == 0 || (i_part_id == 1 && i_state_id == 0)) {
            erase_rect_transparent(hdc, p_rect, p_clip);
            handled = true;
        }
    } else if utf16_eq_ascii_icase(cls, "ItemsView") || utf16_eq_ascii_icase(cls, "ListView") {
        if areas.items_view && (i_part_id == 0 || (i_part_id == 1 && i_state_id == 0)) {
            erase_rect_transparent(hdc, p_rect, p_clip);
            handled = true;
        }
    } else if utf16_eq_ascii_icase(cls, "Status") {
        if areas.status_bar && (i_part_id == 0 || i_part_id == 1) {
            erase_rect_transparent(hdc, p_rect, p_clip);
            handled = true;
        }
    }

    if crate::glass_diag::is_diag_active() {
        let full_cls = String::from_utf16_lossy(full_slice);
        let hwnd_cls = crate::glass_diag::dc_hwnd_class(hdc);
        crate::glass_diag::record_theme_draw(
            &full_cls,
            i_part_id,
            i_state_id,
            handled,
            rc.right - rc.left,
            rc.bottom - rc.top,
            &hwnd_cls,
        );
    }

    if handled {
        Some(S_OK)
    } else {
        None
    }
}

unsafe fn erase_rect_transparent(hdc: HDC, p_rect: *const RECT, p_clip: *const RECT) {
    if hdc.0.is_null() || p_rect.is_null() {
        return;
    }
    let mut rc = *p_rect;
    if !p_clip.is_null() {
        let clip = *p_clip;
        rc.left = rc.left.max(clip.left);
        rc.top = rc.top.max(clip.top);
        rc.right = rc.right.min(clip.right);
        rc.bottom = rc.bottom.min(clip.bottom);
    }
    let w = rc.right - rc.left;
    let h = rc.bottom - rc.top;
    if w > 0 && h > 0 {
        let _ = PatBlt(hdc, rc.left, rc.top, w, h, BLACKNESS);
    }
}

unsafe extern "system" fn draw_theme_bg_hook(
    h_theme: HTHEME,
    hdc: HDC,
    i_part_id: i32,
    i_state_id: i32,
    p_rect: *const RECT,
    p_clip: *const RECT,
) -> HRESULT {
    crate::safety::guard_hook(
        "DrawThemeBackground",
        || {
            if should_suppress_focus_border(h_theme, i_part_id, i_state_id) {
                return S_OK;
            }
            if let Some(hr) = handle_glass_theme_bg(h_theme, hdc, i_part_id, i_state_id, p_rect, p_clip) {
                return hr;
            }
            let orig: DrawThemeBgFn =
                std::mem::transmute(ORIG_DRAW_THEME_BG.load(Ordering::Relaxed));
            orig(h_theme, hdc, i_part_id, i_state_id, p_rect, p_clip)
        },
        || {
            let orig: DrawThemeBgFn =
                std::mem::transmute(ORIG_DRAW_THEME_BG.load(Ordering::Relaxed));
            orig(h_theme, hdc, i_part_id, i_state_id, p_rect, p_clip)
        },
    )
}

unsafe extern "system" fn draw_theme_bg_ex_hook(
    h_theme: HTHEME,
    hdc: HDC,
    i_part_id: i32,
    i_state_id: i32,
    p_rect: *const RECT,
    p_opts: *const DTBGOPTS,
) -> HRESULT {
    crate::safety::guard_hook(
        "DrawThemeBackgroundEx",
        || {
            if should_suppress_focus_border(h_theme, i_part_id, i_state_id) {
                return S_OK;
            }
            const DTBG_CLIPRECT_FLAG: u32 = 0x0000_0001;
            let clip_ptr = if !p_opts.is_null() && ((*p_opts).dwFlags & DTBG_CLIPRECT_FLAG) != 0 {
                &(*p_opts).rcClip as *const RECT
            } else {
                std::ptr::null()
            };
            if let Some(hr) = handle_glass_theme_bg(h_theme, hdc, i_part_id, i_state_id, p_rect, clip_ptr) {
                return hr;
            }
            let orig: DrawThemeBgExFn =
                std::mem::transmute(ORIG_DRAW_THEME_BG_EX.load(Ordering::Relaxed));
            orig(h_theme, hdc, i_part_id, i_state_id, p_rect, p_opts)
        },
        || {
            let orig: DrawThemeBgExFn =
                std::mem::transmute(ORIG_DRAW_THEME_BG_EX.load(Ordering::Relaxed));
            orig(h_theme, hdc, i_part_id, i_state_id, p_rect, p_opts)
        },
    )
}

unsafe extern "C" fn dui_paint_background_hook(
    element: *mut c_void,
    dc: HDC,
    value: *mut c_void,
    rc: *const RECT,
    b: *const RECT,
    c: *const RECT,
    d: *const RECT,
) {
    let suppress_opaque_dui = crate::safety::guard_hook(
        "DirectUI::PaintBackground_check",
        || {
            if element.is_null() || !crate::explorer_glass::is_dc_under_active_glass(dc) {
                return false;
            }
            let role_addr = FN_DUI_ROLE.load(Ordering::Relaxed);
            if role_addr != 0 {
                let get_role: DuiIntFn = std::mem::transmute(role_addr);
                let role = get_role(element);
                if role == ROLE_SYSTEM_LISTITEM || role == ROLE_SYSTEM_OUTLINEITEM {
                    return false;
                }
            }
            if crate::explorer_glass::current_glass_areas().items_view {
                let parent_addr = FN_DUI_PARENT.load(Ordering::Relaxed);
                if parent_addr != 0 {
                    let parent_fn: DuiParentFn = std::mem::transmute(parent_addr);
                    if parent_fn(element).is_null() {
                        erase_rect_transparent(dc, rc, b);
                    }
                }
                return true;
            }
            false
        },
        || false,
    );

    let orig_addr = ORIG_DUI_PAINT_BG.load(Ordering::Relaxed);
    if orig_addr != 0 && !suppress_opaque_dui {
        let orig: DuiPaintBgFn = std::mem::transmute(orig_addr);
        orig(element, dc, value, rc, b, c, d);
    }

    if crate::glass_diag::is_diag_active() && !rc.is_null() {
        let r = *rc;
        let hwnd_cls = crate::glass_diag::dc_hwnd_class(dc);
        crate::glass_diag::record_gdi_fill(
            "DirectUI::PaintBackground",
            &hwnd_cls,
            r.right - r.left,
            r.bottom - r.top,
            0,
            suppress_opaque_dui,
        );
    }

    let snap = live_fx_snapshot();
    if !snap.zebra_stripes || element.is_null() || dc.0.is_null() || rc.is_null() {
        return;
    }

    let role_addr = FN_DUI_ROLE.load(Ordering::Relaxed);
    let idx_addr = FN_DUI_INDEX.load(Ordering::Relaxed);
    let dpi_addr = FN_DUI_DPI.load(Ordering::Relaxed);
    let parent_addr = FN_DUI_PARENT.load(Ordering::Relaxed);
    let ab_addr = FN_ALPHA_BLEND.load(Ordering::Relaxed);
    if role_addr == 0 || idx_addr == 0 || dpi_addr == 0 || parent_addr == 0 || ab_addr == 0 {
        return;
    }

    let role_fn: DuiIntFn = std::mem::transmute(role_addr);
    let idx_fn: DuiIntFn = std::mem::transmute(idx_addr);
    let dpi_fn: DuiIntFn = std::mem::transmute(dpi_addr);
    let parent_fn: DuiParentFn = std::mem::transmute(parent_addr);
    let alpha_blend: AlphaBlendFn = std::mem::transmute(ab_addr);

    if role_fn(element) != ROLE_SYSTEM_LISTITEM {
        return;
    }

    let rect = *rc;
    let w = rect.right - rect.left;
    let h = rect.bottom - rect.top;
    let dpi = dpi_fn(element).max(96);
    let max_compact_h = (56 * dpi + 95) / 96;
    if w <= 0 || h <= 10 || h > max_compact_h {
        return;
    }

    let mut cur = parent_fn(element);
    for _ in 0..3 {
        if cur.is_null() {
            break;
        }
        if role_fn(cur) == ROLE_SYSTEM_OUTLINEITEM {
            return;
        }
        cur = parent_fn(cur);
    }

    let index = idx_fn(element);
    if index < 0 || (index & 1) == 0 {
        return;
    }

    let alpha_pct = snap.zebra_opacity.clamp(2, 40) as u32;
    let alpha = ((alpha_pct * 255) / 100).clamp(4, 110);
    let channel = if is_windows_apps_dark() { alpha } else { 0u32 };
    let premul_bgra = (alpha << 24) | (channel << 16) | (channel << 8) | channel;

    let blend_w = w.min(16384);
    ZEBRA_SURFACE.with(|cell| {
        if let Some(src_dc) = cell.borrow_mut().ensure(premul_bgra) {
            let bf = BlendFunction {
                blend_op: 0,
                blend_flags: 0,
                source_constant_alpha: 255,
                alpha_format: 1,
            };
            let _ = alpha_blend(
                dc,
                rect.left,
                rect.top,
                blend_w,
                h,
                src_dc,
                0,
                0,
                1,
                1,
                bf,
            );
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_zebra_surface_drop_and_release_thread_scratch() {
        assert!(
            std::mem::needs_drop::<ZebraBrushSurface>(),
            "ZebraBrushSurface must implement Drop to free GDI handles"
        );
        // SAFETY: Exercising thread-local 1x1 DIB allocation and cleanup in isolation.
        unsafe {
            ZEBRA_SURFACE.with(|cell| {
                let mut surf = cell.borrow_mut();
                assert!(surf.ensure(0x20FF_FFFF).is_some());
                assert!(!surf.mem_dc.0.is_null());
                assert!(!surf.bmp.0.is_null());
            });
        }
        release_thread_scratch();
        ZEBRA_SURFACE.with(|cell| {
            let surf = cell.borrow();
            assert!(surf.mem_dc.0.is_null());
            assert!(surf.bmp.0.is_null());
        });
    }
}
