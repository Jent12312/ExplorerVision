use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

use explorer_glass_core::{enable_target_per_pixel_alpha, GlassGraphicsContext, GlassSurface};
use windows::core::w;
use windows::Win32::Foundation::{BOOL, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, EndPaint, ExcludeClipRect, GetStockObject, PatBlt, RedrawWindow, RestoreDC, SaveDC,
    ScreenToClient, WindowFromDC, BLACKNESS, BLACK_BRUSH, HDC, PAINTSTRUCT, RDW_ALLCHILDREN,
    RDW_FRAME, RDW_INVALIDATE,
};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, EnumChildWindows, FindWindowW, GetAncestor, GetClassNameW, GetClientRect,
    GetWindow, GetWindowLongPtrW, GetWindowRect, GetWindowThreadProcessId, IsWindow,
    IsWindowVisible, KillTimer, PostMessageW, RegisterWindowMessageW, SendMessageTimeoutW,
    SetTimer, SetWindowsHookExW, UnhookWindowsHookEx, CWPSTRUCT, GA_ROOT, GWL_EXSTYLE, GW_HWNDNEXT,
    HHOOK, SMTO_ABORTIFHUNG, SWP_HIDEWINDOW, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW,
    WH_CALLWNDPROC, WINDOWPOS, WM_ACTIVATE, WM_CTLCOLORBTN, WM_CTLCOLORSTATIC, WM_ERASEBKGND,
    WM_NCDESTROY, WM_NCPAINT, WM_NOTIFY, WM_PAINT, WM_PRINTCLIENT, WM_SETTINGCHANGE, WM_SHOWWINDOW,
    WM_SIZE, WM_THEMECHANGED, WM_TIMER, WM_WINDOWPOSCHANGED,
};

use crate::explorer_glass::{
    cached_is_dark, current_glass_config, current_glass_payload, existing_shared_glass_ctx,
    handle_glass_error, is_glass_mode_active, is_immersive_color_set_settingchange,
    refresh_cached_theme, schedule_idle_trim, shared_glass_ctx,
    should_refresh_wallpaper_on_settingchange, trim_shared_glass_ctx,
};
use crate::safety::guard_hook;

const OVERFLOW_SUBCLASS_ID: usize = 0x4547_4F56; // "EGOV"
const OVERFLOW_CHILD_SUBCLASS_ID: usize = 0x4547_4F43; // "EGOC"
const OV_VIS_TIMER_ID: usize = 0x4547_4F54; // "EGOT"
const OV_IDLE_TEARDOWN_TIMER_ID: usize = 0x4547_4F49; // "EGOI"

static ACTIVE_OVERFLOW_HWNDS: OnceLock<Mutex<HashSet<isize>>> = OnceLock::new();
static SUBCLASSED_OVERFLOW_HWNDS: OnceLock<Mutex<HashSet<isize>>> = OnceLock::new();
static OVERFLOW_SYNC_MSG_ID: OnceLock<u32> = OnceLock::new();
static CACHED_OVERFLOW_HWND: AtomicUsize = AtomicUsize::new(0);

static OV_PAINT_HITS: AtomicU64 = AtomicU64::new(0);
static OV_PRINTCLIENT_HITS: AtomicU64 = AtomicU64::new(0);
static OV_FILLRECT_HITS: AtomicU64 = AtomicU64::new(0);
static OV_PATBLT_HITS: AtomicU64 = AtomicU64::new(0);
static OV_THEME_HITS: AtomicU64 = AtomicU64::new(0);

pub fn record_overflow_fillrect() {
    OV_FILLRECT_HITS.fetch_add(1, Ordering::Relaxed);
}

pub fn record_overflow_patblt() {
    OV_PATBLT_HITS.fetch_add(1, Ordering::Relaxed);
}

pub fn record_overflow_theme() {
    OV_THEME_HITS.fetch_add(1, Ordering::Relaxed);
}

unsafe fn query_window_band_safe(hwnd: HWND) -> u32 {
    if hwnd.0.is_null() {
        return 0;
    }
    type FnGetWindowBand = unsafe extern "system" fn(HWND, *mut u32) -> BOOL;
    let Ok(user32) = GetModuleHandleW(w!("user32.dll")) else {
        return 0;
    };
    let Some(proc) = GetProcAddress(user32, windows::core::s!("GetWindowBand")) else {
        return 0;
    };
    let get_band: FnGetWindowBand = std::mem::transmute(proc);
    let mut band = 0u32;
    if get_band(hwnd, &mut band).as_bool() {
        band
    } else {
        0
    }
}

unsafe extern "system" fn count_children_proc(_hwnd: HWND, lparam: LPARAM) -> BOOL {
    let cnt = &mut *(lparam.0 as *mut u32);
    *cnt = cnt.saturating_add(1);
    BOOL(1)
}

unsafe fn write_overflow_diag(hwnd: HWND, attach_status: &str, backdrop_hwnd: HWND) {
    if !crate::glass_diag::is_diag_active() {
        return;
    }
    let target_band = query_window_band_safe(hwnd);
    let backdrop_band = query_window_band_safe(backdrop_hwnd);
    let next_is_backdrop =
        !backdrop_hwnd.0.is_null() && GetWindow(hwnd, GW_HWNDNEXT).ok() == Some(backdrop_hwnd);
    let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
    let mut rc = RECT::default();
    let _ = GetWindowRect(hwnd, &mut rc);
    let mut child_count = 0u32;
    let _ = EnumChildWindows(
        hwnd,
        Some(count_children_proc),
        LPARAM(&mut child_count as *mut u32 as isize),
    );
    let line = format!(
        "hwnd=0x{:X} band={} bd=0x{:X} bd_band={} next_is_bd={} ex=0x{:X} rect={},{},{},{} children={} status={} paint={} printclient={} fillrect={} patblt={} theme={}\r\n",
        hwnd.0 as usize,
        target_band,
        backdrop_hwnd.0 as usize,
        backdrop_band,
        next_is_backdrop as u8,
        ex_style as usize,
        rc.left,
        rc.top,
        rc.right,
        rc.bottom,
        child_count,
        attach_status,
        OV_PAINT_HITS.load(Ordering::Relaxed),
        OV_PRINTCLIENT_HITS.load(Ordering::Relaxed),
        OV_FILLRECT_HITS.load(Ordering::Relaxed),
        OV_PATBLT_HITS.load(Ordering::Relaxed),
        OV_THEME_HITS.load(Ordering::Relaxed),
    );
    let path = explorer_tags_core::TagsStore::app_data_dir().join("overflow_diag.txt");
    let _ = std::fs::write(path, line);
}

thread_local! {
    static OV_SURFACES: RefCell<HashMap<isize, GlassSurface>> = RefCell::new(HashMap::new());
    static OV_APPLIED_STATE: RefCell<HashMap<isize, (u64, bool)>> = RefCell::new(HashMap::new());
    static OV_CHILD_SUBCLASSES: RefCell<HashMap<isize, HashSet<isize>>> = RefCell::new(HashMap::new());
    static IN_OV_OP: Cell<bool> = const { Cell::new(false) };
    static IN_OV_ACCENT_OP: Cell<bool> = const { Cell::new(false) };
    static OVERFLOW_PAINT_DEPTH: Cell<u32> = const { Cell::new(0) };
}

pub fn active_overflow_surface_count() -> usize {
    active_lock().lock().map(|s| s.len()).unwrap_or(0)
}

struct OverflowPaintGuard;

impl OverflowPaintGuard {
    fn enter() -> Self {
        OVERFLOW_PAINT_DEPTH.with(|d| d.set(d.get().saturating_add(1)));
        Self
    }
}

impl Drop for OverflowPaintGuard {
    fn drop(&mut self) {
        OVERFLOW_PAINT_DEPTH.with(|d| d.set(d.get().saturating_sub(1)));
    }
}

pub fn in_overflow_accent_op() -> bool {
    IN_OV_ACCENT_OP.with(|f| f.get())
}

struct OvOpGuard;

impl OvOpGuard {
    fn try_enter() -> Option<Self> {
        IN_OV_OP.with(|flag| {
            if flag.get() {
                None
            } else {
                flag.set(true);
                Some(Self)
            }
        })
    }
}

impl Drop for OvOpGuard {
    fn drop(&mut self) {
        IN_OV_OP.with(|flag| flag.set(false));
    }
}

fn active_lock() -> &'static Mutex<HashSet<isize>> {
    ACTIVE_OVERFLOW_HWNDS.get_or_init(|| Mutex::new(HashSet::new()))
}

fn subclassed_lock() -> &'static Mutex<HashSet<isize>> {
    SUBCLASSED_OVERFLOW_HWNDS.get_or_init(|| Mutex::new(HashSet::new()))
}

fn ov_sync_msg_id() -> u32 {
    *OVERFLOW_SYNC_MSG_ID.get_or_init(|| {
        // SAFETY: Registering a process-wide custom Win32 window message identifier.
        unsafe { RegisterWindowMessageW(w!("ExplorerTagsOverflowGlassSyncMsg")) }
    })
}

pub fn is_tray_overflow_glass_active() -> bool {
    is_glass_mode_active() && current_glass_config().shell_surfaces.tray_overflow
}

pub fn is_hwnd_active_overflow(hwnd: HWND) -> bool {
    if hwnd.0.is_null() || !is_tray_overflow_glass_active() {
        return false;
    }
    active_lock()
        .lock()
        .map(|s| s.contains(&(hwnd.0 as isize)))
        .unwrap_or(false)
}

pub fn is_dc_under_active_overflow(hdc: HDC) -> bool {
    if hdc.is_invalid() || !is_tray_overflow_glass_active() {
        return false;
    }
    // SAFETY: Resolving top-level ancestor HWND owning `hdc` for overflow membership check.
    let hwnd = unsafe { WindowFromDC(hdc) };
    if hwnd.0.is_null() {
        return false;
    }
    // SAFETY: Resolving root ancestor HWND.
    let root = unsafe { GetAncestor(hwnd, GA_ROOT) };
    let target = if root.0.is_null() { hwnd } else { root };
    is_hwnd_active_overflow(target)
}

pub fn is_dc_or_thread_under_active_overflow(hdc: HDC) -> bool {
    is_tray_overflow_glass_active()
        && (OVERFLOW_PAINT_DEPTH.with(|d| d.get() > 0) || is_dc_under_active_overflow(hdc))
}

pub fn is_overflow_window_class(hwnd: HWND) -> bool {
    if hwnd.0.is_null() {
        return false;
    }
    let mut cls = [0u16; 64];
    // SAFETY: Reading Win32 class name into a stack buffer for a live HWND.
    let len = unsafe { GetClassNameW(hwnd, &mut cls) };
    if len <= 0 {
        return false;
    }
    let target = b"NotifyIconOverflowWindow";
    let slice = &cls[..len as usize];
    slice.len() == target.len()
        && slice
            .iter()
            .zip(target.iter())
            .all(|(&w, &b)| w == b as u16)
}

unsafe fn is_toolbar_class(hwnd: HWND) -> bool {
    let mut cls = [0u16; 64];
    let len = GetClassNameW(hwnd, &mut cls);
    if len <= 0 {
        return false;
    }
    let target = b"ToolbarWindow32";
    let slice = &cls[..len as usize];
    slice.len() == target.len()
        && slice
            .iter()
            .zip(target.iter())
            .all(|(&w, &b)| w == b as u16)
}

unsafe extern "system" fn ov_child_subclass_proc(
    hwnd: HWND,
    umsg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _uid: usize,
    ref_data: usize,
) -> LRESULT {
    guard_hook(
        "ov_child_subclass",
        || {
            if umsg == WM_NCDESTROY {
                let key = hwnd.0 as isize;
                OV_CHILD_SUBCLASSES.with(|m| {
                    if let Ok(mut map) = m.try_borrow_mut() {
                        if let Some(set) = map.get_mut(&(ref_data as isize)) {
                            set.remove(&key);
                        }
                    }
                });
                let _ = RemoveWindowSubclass(
                    hwnd,
                    Some(ov_child_subclass_proc),
                    OVERFLOW_CHILD_SUBCLASS_ID,
                );
                return DefSubclassProc(hwnd, umsg, wparam, lparam);
            }

            if umsg == WM_ERASEBKGND && wparam.0 != 0 {
                let parent = HWND(ref_data as *mut c_void);
                if is_hwnd_active_overflow(parent) {
                    let mut rc = RECT::default();
                    if GetClientRect(hwnd, &mut rc).is_ok() {
                        let _ = PatBlt(
                            HDC(wparam.0 as *mut c_void),
                            0,
                            0,
                            rc.right - rc.left,
                            rc.bottom - rc.top,
                            BLACKNESS,
                        );
                    }
                    return LRESULT(1);
                }
            }
            // Buffered toolbar painting uses WM_PRINTCLIENT to render the icons, too.
            if umsg == WM_PAINT || umsg == WM_PRINTCLIENT {
                let parent = HWND(ref_data as *mut c_void);
                if is_hwnd_active_overflow(parent) {
                    if umsg == WM_PRINTCLIENT {
                        OV_PRINTCLIENT_HITS.fetch_add(1, Ordering::Relaxed);
                    }
                    let _paint_guard = OverflowPaintGuard::enter();
                    return DefSubclassProc(hwnd, umsg, wparam, lparam);
                }
            }
            DefSubclassProc(hwnd, umsg, wparam, lparam)
        },
        || DefSubclassProc(hwnd, umsg, wparam, lparam),
    )
}

unsafe extern "system" fn enum_ov_child_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    if !is_toolbar_class(hwnd) {
        return BOOL(1);
    }
    let root_key = lparam.0 as isize;
    let key = hwnd.0 as isize;
    let already = OV_CHILD_SUBCLASSES.with(|m| {
        m.try_borrow()
            .ok()
            .and_then(|map| map.get(&root_key).map(|s| s.contains(&key)))
            .unwrap_or(false)
    });
    if !already
        && SetWindowSubclass(
            hwnd,
            Some(ov_child_subclass_proc),
            OVERFLOW_CHILD_SUBCLASS_ID,
            root_key as usize,
        )
        .as_bool()
    {
        OV_CHILD_SUBCLASSES.with(|m| {
            if let Ok(mut map) = m.try_borrow_mut() {
                map.entry(root_key).or_default().insert(key);
            }
        });
    }
    BOOL(1)
}

unsafe fn attach_ov_child_subclasses(hwnd: HWND) {
    let _ = EnumChildWindows(hwnd, Some(enum_ov_child_proc), LPARAM(hwnd.0 as isize));
}

unsafe fn detach_ov_child_subclasses(root_key: isize) {
    let removed = OV_CHILD_SUBCLASSES.with(|m| {
        m.try_borrow_mut()
            .ok()
            .and_then(|mut map| map.remove(&root_key))
    });
    if let Some(set) = removed {
        for raw in set {
            let child = HWND(raw as *mut c_void);
            if IsWindow(child).as_bool() {
                let _ = RemoveWindowSubclass(
                    child,
                    Some(ov_child_subclass_proc),
                    OVERFLOW_CHILD_SUBCLASS_ID,
                );
            }
        }
    }
}

unsafe fn is_overflow_really_visible(hwnd: HWND) -> bool {
    if hwnd.0.is_null() || !IsWindow(hwnd).as_bool() || !IsWindowVisible(hwnd).as_bool() {
        return false;
    }
    let mut cloaked = 0u32;
    if DwmGetWindowAttribute(
        hwnd,
        DWMWA_CLOAKED,
        &mut cloaked as *mut u32 as *mut c_void,
        std::mem::size_of::<u32>() as u32,
    )
    .is_ok()
        && cloaked != 0
    {
        return false;
    }
    let mut rc = RECT::default();
    if GetWindowRect(hwnd, &mut rc).is_err() {
        return false;
    }
    (rc.right - rc.left) > 4 && (rc.bottom - rc.top) > 4
}

unsafe fn hide_overflow_backdrop_and_stop_timer(hwnd: HWND, key: isize) {
    let mut had_surface = false;
    OV_SURFACES.with(|m| {
        if let Ok(map) = m.try_borrow() {
            if let Some(surf) = map.get(&key) {
                surf.hide_backdrop();
                had_surface = true;
            }
        }
    });
    if !hwnd.0.is_null() && IsWindow(hwnd).as_bool() {
        let _ = KillTimer(hwnd, OV_VIS_TIMER_ID);
        if had_surface {
            let _ = SetTimer(hwnd, OV_IDLE_TEARDOWN_TIMER_ID, 8000, None);
        }
    }
}

unsafe fn teardown_idle_overflow_surface(hwnd: HWND, key: isize) {
    let _ = KillTimer(hwnd, OV_IDLE_TEARDOWN_TIMER_ID);
    if is_overflow_really_visible(hwnd) {
        return;
    }
    let removed =
        OV_SURFACES.with(|m| m.try_borrow_mut().ok().and_then(|mut map| map.remove(&key)));
    let _ = OV_APPLIED_STATE
        .with(|m| m.try_borrow_mut().ok().and_then(|mut map| map.remove(&key)));
    if let Ok(mut set) = active_lock().lock() {
        set.remove(&key);
    }
    if let Some(mut surf) = removed {
        IN_OV_ACCENT_OP.with(|f| f.set(true));
        if let Some(ctx) = existing_shared_glass_ctx() {
            surf.detach(&ctx);
        }
        drop(surf);
        IN_OV_ACCENT_OP.with(|f| f.set(false));
        trim_shared_glass_ctx();
    }
}

unsafe fn sync_overflow_on_ui_thread(hwnd: HWND, force_style: bool) {
    let Some(_op_guard) = OvOpGuard::try_enter() else {
        return;
    };
    let key = hwnd.0 as isize;
    let active = is_tray_overflow_glass_active();

    if !active {
        let _ = KillTimer(hwnd, OV_VIS_TIMER_ID);
        let _ = KillTimer(hwnd, OV_IDLE_TEARDOWN_TIMER_ID);
        if let Ok(mut set) = active_lock().lock() {
            set.remove(&key);
        }
        let removed =
            OV_SURFACES.with(|m| m.try_borrow_mut().ok().and_then(|mut map| map.remove(&key)));
        let _ =
            OV_APPLIED_STATE.with(|m| m.try_borrow_mut().ok().and_then(|mut map| map.remove(&key)));
        if let Some(mut surf) = removed {
            detach_ov_child_subclasses(key);
            IN_OV_ACCENT_OP.with(|f| f.set(true));
            if let Some(ctx) = existing_shared_glass_ctx() {
                surf.detach(&ctx);
            }
            drop(surf);
            IN_OV_ACCENT_OP.with(|f| f.set(false));
            let _ = RedrawWindow(
                hwnd,
                None,
                None,
                RDW_FRAME | RDW_INVALIDATE | RDW_ALLCHILDREN,
            );
            schedule_idle_trim();
        }
        return;
    }

    if !is_overflow_really_visible(hwnd) {
        hide_overflow_backdrop_and_stop_timer(hwnd, key);
        return;
    }

    let _ = KillTimer(hwnd, OV_IDLE_TEARDOWN_TIMER_ID);
    let payload = current_glass_payload();
    crate::gdi_alpha::ensure_lazy_iat_hooks_installed();
    let is_dark = cached_is_dark();
    let style = payload
        .config
        .shell_flyout_surface_style(is_dark, payload.config.corner_radius);

    let Some(ctx_arc) = shared_glass_ctx() else {
        return;
    };
    let ctx: &GlassGraphicsContext = &ctx_arc;

    let exists = OV_SURFACES.with(|m| {
        m.try_borrow()
            .map(|map| map.contains_key(&key))
            .unwrap_or(false)
    });

    if exists {
        let applied =
            OV_APPLIED_STATE.with(|st| st.try_borrow().ok().and_then(|m| m.get(&key).copied()));
        let next_key = (payload.revision, is_dark);
        let mut bd_hwnd = HWND::default();
        let mut device_lost = false;
        OV_SURFACES.with(|m| {
            if let Ok(mut map) = m.try_borrow_mut() {
                if let Some(surf) = map.get_mut(&key) {
                    if force_style || applied != Some(next_key) {
                        IN_OV_ACCENT_OP.with(|f| f.set(true));
                        enable_target_per_pixel_alpha(hwnd);
                        IN_OV_ACCENT_OP.with(|f| f.set(false));
                        if let Err(e) = surf.apply_style(ctx, &style, None) {
                            device_lost |= handle_glass_error(&e);
                        }
                        if !device_lost {
                            OV_APPLIED_STATE.with(|st| {
                                if let Ok(mut sm) = st.try_borrow_mut() {
                                    sm.insert(key, next_key);
                                }
                            });
                        }
                    }
                    if !device_lost {
                        if let Err(e) = surf.ensure_z_order(ctx) {
                            device_lost |= handle_glass_error(&e);
                        }
                    }
                    bd_hwnd = surf.backdrop_hwnd();
                }
                if device_lost {
                    map.remove(&key);
                }
            }
        });
        if device_lost {
            let _ = OV_APPLIED_STATE
                .with(|st| st.try_borrow_mut().ok().and_then(|mut sm| sm.remove(&key)));
            let _ = PostMessageW(hwnd, ov_sync_msg_id(), WPARAM(1), LPARAM(0));
            return;
        }
        attach_ov_child_subclasses(hwnd);
        if force_style || applied != Some(next_key) {
            let _ = RedrawWindow(hwnd, None, None, RDW_INVALIDATE | RDW_ALLCHILDREN);
        }
        let _ = SetTimer(hwnd, OV_VIS_TIMER_ID, 80, None);
        write_overflow_diag(hwnd, "synced", bd_hwnd);
    } else {
        if let Ok(mut set) = active_lock().lock() {
            set.insert(key);
        }
        IN_OV_ACCENT_OP.with(|f| f.set(true));
        let attach_res = GlassSurface::attach_flyout(ctx, hwnd, &payload.capability, &style);
        IN_OV_ACCENT_OP.with(|f| f.set(false));
        match attach_res {
            Ok(surf) => {
                let bd_hwnd = surf.backdrop_hwnd();
                OV_SURFACES.with(|m| {
                    if let Ok(mut map) = m.try_borrow_mut() {
                        map.insert(key, surf);
                    }
                });
                OV_APPLIED_STATE.with(|st| {
                    if let Ok(mut sm) = st.try_borrow_mut() {
                        sm.insert(key, (payload.revision, is_dark));
                    }
                });
                attach_ov_child_subclasses(hwnd);
                let _ = SetTimer(hwnd, OV_VIS_TIMER_ID, 80, None);
                let _ = RedrawWindow(
                    hwnd,
                    None,
                    None,
                    RDW_FRAME | RDW_INVALIDATE | RDW_ALLCHILDREN,
                );
                write_overflow_diag(hwnd, "attached", bd_hwnd);
            }
            Err(err) => {
                handle_glass_error(&err);
                if let Ok(mut set) = active_lock().lock() {
                    set.remove(&key);
                }
                let status = format!("attach_err:{err:?}");
                write_overflow_diag(hwnd, &status, HWND::default());
            }
        }
    }
}

// The parent can repaint after ToolbarWindow32 without WS_CLIPCHILDREN. Exclude its
// live bounds only on the parent DC. A WM_PRINTCLIENT buffer still needs the full base.
unsafe fn erase_parent_background(hwnd: HWND, hdc: HDC) {
    let saved = SaveDC(hdc);
    if saved == 0 {
        return;
    }
    OV_CHILD_SUBCLASSES.with(|children| {
        if let Ok(map) = children.try_borrow() {
            if let Some(set) = map.get(&(hwnd.0 as isize)) {
                for &raw in set {
                    let child = HWND(raw as *mut c_void);
                    let mut rc = RECT::default();
                    if IsWindowVisible(child).as_bool() && GetWindowRect(child, &mut rc).is_ok() {
                        let mut pt = POINT {
                            x: rc.left,
                            y: rc.top,
                        };
                        if ScreenToClient(hwnd, &mut pt).as_bool() {
                            let _ = ExcludeClipRect(
                                hdc,
                                pt.x,
                                pt.y,
                                pt.x + (rc.right - rc.left),
                                pt.y + (rc.bottom - rc.top),
                            );
                        }
                    }
                }
            }
        }
    });
    let mut rc = RECT::default();
    if GetClientRect(hwnd, &mut rc).is_ok() {
        let _ = PatBlt(hdc, 0, 0, rc.right, rc.bottom, BLACKNESS);
    }
    let _ = RestoreDC(hdc, saved);
}

unsafe extern "system" fn overflow_glass_subclass_proc(
    hwnd: HWND,
    umsg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _uid: usize,
    _ref_data: usize,
) -> LRESULT {
    guard_hook(
        "overflow_glass_subclass",
        || {
            let key = hwnd.0 as isize;
            if umsg == ov_sync_msg_id() {
                sync_overflow_on_ui_thread(hwnd, true);
                return LRESULT(0);
            }
            if umsg == WM_ERASEBKGND && wparam.0 != 0 && is_hwnd_active_overflow(hwnd) {
                erase_parent_background(hwnd, HDC(wparam.0 as *mut c_void));
                return LRESULT(1);
            }
            if umsg == WM_PRINTCLIENT && wparam.0 != 0 && is_hwnd_active_overflow(hwnd) {
                let mut rc = RECT::default();
                if GetClientRect(hwnd, &mut rc).is_ok() {
                    let _ = PatBlt(
                        HDC(wparam.0 as *mut c_void),
                        0,
                        0,
                        rc.right - rc.left,
                        rc.bottom - rc.top,
                        BLACKNESS,
                    );
                }
                OV_PRINTCLIENT_HITS.fetch_add(1, Ordering::Relaxed);
                return LRESULT(0);
            }
            if umsg == WM_NOTIFY && is_hwnd_active_overflow(hwnd) {
                let _paint_guard = OverflowPaintGuard::enter();
                return DefSubclassProc(hwnd, umsg, wparam, lparam);
            }
            if umsg == WM_PAINT && is_hwnd_active_overflow(hwnd) {
                OV_PAINT_HITS.fetch_add(1, Ordering::Relaxed);
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                if !hdc.is_invalid() {
                    erase_parent_background(hwnd, hdc);
                }
                let _ = EndPaint(hwnd, &ps);
                return LRESULT(0);
            }
            if umsg == WM_NCPAINT && is_hwnd_active_overflow(hwnd) {
                return LRESULT(0);
            }
            if (umsg == WM_CTLCOLORSTATIC || umsg == WM_CTLCOLORBTN)
                && is_hwnd_active_overflow(hwnd)
            {
                let brush = GetStockObject(BLACK_BRUSH);
                return LRESULT(brush.0 as isize);
            }
            if umsg == WM_TIMER && wparam.0 == OV_VIS_TIMER_ID {
                if !is_tray_overflow_glass_active() || !is_overflow_really_visible(hwnd) {
                    hide_overflow_backdrop_and_stop_timer(hwnd, key);
                }
                return LRESULT(0);
            }
            if umsg == WM_TIMER && wparam.0 == OV_IDLE_TEARDOWN_TIMER_ID {
                teardown_idle_overflow_surface(hwnd, key);
                return LRESULT(0);
            }
            if umsg == WM_ACTIVATE && (wparam.0 & 0xFFFF) == 0 {
                let res = DefSubclassProc(hwnd, umsg, wparam, lparam);
                if !is_overflow_really_visible(hwnd) {
                    hide_overflow_backdrop_and_stop_timer(hwnd, key);
                } else {
                    let _ = PostMessageW(hwnd, ov_sync_msg_id(), WPARAM(0), LPARAM(0));
                }
                return res;
            }
            if umsg == WM_SHOWWINDOW {
                if wparam.0 != 0 {
                    if is_hwnd_active_overflow(hwnd) {
                        IN_OV_ACCENT_OP.with(|f| f.set(true));
                        enable_target_per_pixel_alpha(hwnd);
                        IN_OV_ACCENT_OP.with(|f| f.set(false));
                    }
                    let res = DefSubclassProc(hwnd, umsg, wparam, lparam);
                    sync_overflow_on_ui_thread(hwnd, false);
                    return res;
                } else {
                    hide_overflow_backdrop_and_stop_timer(hwnd, key);
                }
            } else if umsg == WM_WINDOWPOSCHANGED && lparam.0 != 0 {
                let wp = *(lparam.0 as *const WINDOWPOS);
                if (wp.flags & SWP_HIDEWINDOW).0 != 0 {
                    hide_overflow_backdrop_and_stop_timer(hwnd, key);
                } else if (wp.flags & SWP_SHOWWINDOW).0 != 0
                    || (wp.flags & SWP_NOSIZE).0 == 0
                    || (wp.flags & SWP_NOMOVE).0 == 0
                    || (wp.flags & SWP_NOZORDER).0 == 0
                {
                    if (wp.flags & SWP_SHOWWINDOW).0 != 0 && is_hwnd_active_overflow(hwnd) {
                        IN_OV_ACCENT_OP.with(|f| f.set(true));
                        enable_target_per_pixel_alpha(hwnd);
                        IN_OV_ACCENT_OP.with(|f| f.set(false));
                    }
                    let res = DefSubclassProc(hwnd, umsg, wparam, lparam);
                    sync_overflow_on_ui_thread(hwnd, false);
                    if (wp.flags & SWP_SHOWWINDOW).0 != 0 && is_hwnd_active_overflow(hwnd) {
                        let _ = RedrawWindow(hwnd, None, None, RDW_INVALIDATE | RDW_ALLCHILDREN);
                    }
                    return res;
                }
            } else if umsg == WM_SIZE {
                if is_overflow_really_visible(hwnd) {
                    sync_overflow_on_ui_thread(hwnd, false);
                }
            } else if umsg == WM_SETTINGCHANGE {
                let wp_changed = should_refresh_wallpaper_on_settingchange(wparam.0, lparam.0);
                let theme_changed = is_immersive_color_set_settingchange(wparam.0, lparam.0);
                if wp_changed {
                    if let Some(ctx) = existing_shared_glass_ctx() {
                        OV_SURFACES.with(|m| {
                            if let Ok(mut map) = m.try_borrow_mut() {
                                if let Some(surf) = map.get_mut(&key) {
                                    let _ = surf.refresh_wallpaper(&ctx);
                                }
                            }
                        });
                    }
                }
                if theme_changed {
                    refresh_cached_theme();
                    OV_APPLIED_STATE.with(|st| {
                        if let Ok(mut m) = st.try_borrow_mut() {
                            m.remove(&key);
                        }
                    });
                    sync_overflow_on_ui_thread(hwnd, true);
                }
            } else if umsg == WM_THEMECHANGED {
                refresh_cached_theme();
                OV_APPLIED_STATE.with(|st| {
                    if let Ok(mut m) = st.try_borrow_mut() {
                        m.remove(&key);
                    }
                });
                sync_overflow_on_ui_thread(hwnd, true);
            } else if umsg == WM_NCDESTROY {
                let _ = KillTimer(hwnd, OV_VIS_TIMER_ID);
                let _ = KillTimer(hwnd, OV_IDLE_TEARDOWN_TIMER_ID);
                detach_ov_child_subclasses(key);
                let removed = OV_SURFACES
                    .with(|m| m.try_borrow_mut().ok().and_then(|mut map| map.remove(&key)));
                let _ = OV_APPLIED_STATE
                    .with(|m| m.try_borrow_mut().ok().and_then(|mut map| map.remove(&key)));
                if let Some(mut surf) = removed {
                    if let Some(ctx) = existing_shared_glass_ctx() {
                        surf.detach_on_destroy(&ctx);
                    } else {
                        surf.mark_target_destroyed();
                    }
                }
                if let Ok(mut set) = active_lock().lock() {
                    set.remove(&key);
                }
                if let Ok(mut set) = subclassed_lock().lock() {
                    set.remove(&key);
                }
                let _ = RemoveWindowSubclass(
                    hwnd,
                    Some(overflow_glass_subclass_proc),
                    OVERFLOW_SUBCLASS_ID,
                );
            }

            DefSubclassProc(hwnd, umsg, wparam, lparam)
        },
        || DefSubclassProc(hwnd, umsg, wparam, lparam),
    )
}

unsafe extern "system" fn one_shot_ov_callwnd_hook(
    code: i32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if code >= 0 && lparam.0 != 0 {
        let cwp = &*(lparam.0 as *const CWPSTRUCT);
        if cwp.message == ov_sync_msg_id() {
            let key = cwp.hwnd.0 as isize;
            let already = subclassed_lock()
                .lock()
                .map(|s| s.contains(&key))
                .unwrap_or(false);
            if !already {
                if SetWindowSubclass(
                    cwp.hwnd,
                    Some(overflow_glass_subclass_proc),
                    OVERFLOW_SUBCLASS_ID,
                    0,
                )
                .as_bool()
                {
                    if let Ok(mut set) = subclassed_lock().lock() {
                        set.insert(key);
                    }
                }
            }
        }
    }
    CallNextHookEx(HHOOK::default(), code, wparam, lparam)
}

pub fn sync_tray_overflow_window(force_sync: bool) {
    // SAFETY: Finding and syncing `NotifyIconOverflowWindow` belonging to the current `explorer.exe` process.
    unsafe {
        let mut hwnd = HWND(CACHED_OVERFLOW_HWND.load(Ordering::Acquire) as *mut c_void);
        if hwnd.0.is_null() || !IsWindow(hwnd).as_bool() || !is_overflow_window_class(hwnd) {
            hwnd = FindWindowW(w!("NotifyIconOverflowWindow"), None).unwrap_or_default();
            CACHED_OVERFLOW_HWND.store(hwnd.0 as usize, Ordering::Release);
        }
        if hwnd.0.is_null() {
            return;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid != std::process::id() {
            return;
        }

        let key = hwnd.0 as isize;
        let already = subclassed_lock()
            .lock()
            .map(|s| s.contains(&key))
            .unwrap_or(false);
        if already && !force_sync {
            return;
        }

        let msg = ov_sync_msg_id();
        if already {
            let mut res = 0usize;
            let _ = SendMessageTimeoutW(
                hwnd,
                msg,
                WPARAM(0),
                LPARAM(0),
                SMTO_ABORTIFHUNG,
                80,
                Some(&mut res),
            );
            return;
        }

        let tid = GetWindowThreadProcessId(hwnd, None);
        if tid == 0 {
            return;
        }
        if let Ok(hook) =
            SetWindowsHookExW(WH_CALLWNDPROC, Some(one_shot_ov_callwnd_hook), None, tid)
        {
            let mut res = 0usize;
            let _ = SendMessageTimeoutW(
                hwnd,
                msg,
                WPARAM(0),
                LPARAM(0),
                SMTO_ABORTIFHUNG,
                80,
                Some(&mut res),
            );
            let _ = UnhookWindowsHookEx(hook);
        }
    }
}
