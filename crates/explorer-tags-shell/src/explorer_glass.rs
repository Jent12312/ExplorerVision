use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock, RwLock};

use explorer_glass_core::{
    disable_target_per_pixel_alpha, enable_target_per_pixel_alpha, CaptionButton,
    ExplorerBackdropMode, ExplorerGlassAreas, GlassConfig, GlassGraphicsContext, GlassSurface,
};
use explorer_glass_dwm::{detect_os_build, load_cached_probe, read_dwmapi_fingerprint};
use explorer_tags_core::{
    detect_system_theme, load_glass_config, read_glass_shm_snapshot, wait_for_glass_update,
    GlassLivePayload, TagsStore,
};
use minhook::MinHook;
use windows::core::HRESULT;
use windows::Win32::Foundation::{BOOL, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromWindow, PatBlt, RedrawWindow, WindowFromDC, BLACKNESS, HDC,
    MONITORINFO, MONITOR_DEFAULTTONEAREST, PAINTSTRUCT, RDW_ALLCHILDREN, RDW_FRAME, RDW_INVALIDATE,
};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, ReleaseCapture, SetCapture, TrackMouseEvent, TME_LEAVE, TME_NONCLIENT,
    TRACKMOUSEEVENT, VK_CONTROL, VK_MENU, VK_SHIFT,
};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, EnumChildWindows, EnumWindows, GetAncestor, GetClassNameW, GetClientRect,
    GetCursorPos, GetDesktopWindow, GetForegroundWindow, GetSystemMenu, GetWindowLongPtrW,
    GetWindowRect, GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible, IsZoomed,
    KillTimer, LoadCursorW, PostMessageW, RegisterWindowMessageW, SendMessageTimeoutW,
    SendMessageW, SetCursor, SetTimer, SetWindowLongPtrW, SetWindowPos, SetWindowsHookExW,
    TrackPopupMenu, UnhookWindowsHookEx, CWPSTRUCT, GA_PARENT, GA_ROOT, GWL_STYLE, HHOOK,
    HTCAPTION, HTTRANSPARENT, MINMAXINFO, SC_CLOSE, SC_MAXIMIZE, SC_MINIMIZE, SC_MOVE, SC_RESTORE,
    SMTO_ABORTIFHUNG, SWP_FRAMECHANGED, SWP_HIDEWINDOW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    SWP_NOZORDER, SWP_SHOWWINDOW, TPM_RETURNCMD, TPM_RIGHTBUTTON, WH_CALLWNDPROC, WINDOWPOS,
    WM_ACTIVATE, WM_CAPTURECHANGED, WM_DESTROY, WM_DISPLAYCHANGE, WM_DPICHANGED,
    WM_DWMCOMPOSITIONCHANGED, WM_ENTERSIZEMOVE, WM_ERASEBKGND, WM_EXITSIZEMOVE, WM_GETMINMAXINFO,
    WM_HSCROLL, WM_KEYDOWN, WM_LBUTTONUP, WM_MOUSEWHEEL, WM_MOUSEMOVE, WM_MOVE, WM_NCACTIVATE,
    WM_NCDESTROY, WM_NCHITTEST, WM_NCLBUTTONDBLCLK, WM_NCLBUTTONDOWN, WM_NCLBUTTONUP,
    WM_NCMOUSELEAVE, WM_NCMOUSEMOVE, WM_NCPAINT, WM_NCRBUTTONDBLCLK, WM_NCRBUTTONDOWN,
    WM_NCRBUTTONUP, WM_SETCURSOR, WM_SETTINGCHANGE, WM_SHOWWINDOW, WM_SIZE, WM_SYSCOMMAND,
    WM_THEMECHANGED, WM_TIMER, WM_VSCROLL, WM_WINDOWPOSCHANGED, WM_WINDOWPOSCHANGING, WS_BORDER,
    WS_CAPTION, WS_THICKFRAME,
};

use crate::safety::{guard_hook, is_glass_disabled, reset_kill_switch, trigger_kill_switch};
use crate::titlebar_glass::CaptionOverlayChild;

const SUBCLASS_ID: usize = 0x4547_4C53; // "EGLS"
const CHILD_SUBCLASS_ID: usize = 0x4547_4348; // "EGCH"
const ZSYNC_TIMER_ID: usize = 0x4547_5A53; // "EGZS"

type FnDwmExtendFrameIntoClientArea =
    unsafe extern "system" fn(HWND, *const MARGINS) -> HRESULT;
type FnBeginPaint = unsafe extern "system" fn(HWND, *mut PAINTSTRUCT) -> HDC;
type FnEndPaint = unsafe extern "system" fn(HWND, *const PAINTSTRUCT) -> BOOL;

static ORIG_DWM_EXTEND_FRAME: AtomicUsize = AtomicUsize::new(0);
static ORIG_BEGIN_PAINT: AtomicUsize = AtomicUsize::new(0);
static ORIG_END_PAINT: AtomicUsize = AtomicUsize::new(0);
static LIVE_PAYLOAD: OnceLock<RwLock<GlassLivePayload>> = OnceLock::new();
static ACTIVE_GLASS_HWNDS: OnceLock<Mutex<HashSet<isize>>> = OnceLock::new();
static EXCLUDED_HWNDS: OnceLock<Mutex<HashSet<isize>>> = OnceLock::new();
static SUBCLASSED_HWNDS: OnceLock<Mutex<HashSet<isize>>> = OnceLock::new();
static SYNC_MSG_ID: OnceLock<u32> = OnceLock::new();
static LAST_REVISION: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy)]
struct LiveResizeState {
    hwnd_raw: isize,
    hit_test: u32,
    start_pt: POINT,
    start_rc: RECT,
}

thread_local! {
    static THREAD_GFX_CTX: RefCell<Option<GlassGraphicsContext>> = const { RefCell::new(None) };
    static THREAD_SURFACES: RefCell<HashMap<isize, GlassSurface>> = RefCell::new(HashMap::new());
    static THREAD_SAVED_STYLES: RefCell<HashMap<isize, isize>> = RefCell::new(HashMap::new());
    static THREAD_LIVE_RESIZE: RefCell<Option<LiveResizeState>> = const { RefCell::new(None) };
    static THREAD_CAPTION_OVERLAYS: RefCell<HashMap<isize, CaptionOverlayChild>> = RefCell::new(HashMap::new());
    static THREAD_CAPTION_STATE: RefCell<HashMap<isize, (CaptionButton, CaptionButton, bool)>> = RefCell::new(HashMap::new());
    static THREAD_CHILD_SUBCLASSES: RefCell<HashMap<isize, HashSet<isize>>> = RefCell::new(HashMap::new());
    static THREAD_APPLIED_STATE: RefCell<HashMap<isize, (u64, bool)>> = RefCell::new(HashMap::new());
    static IN_GLASS_DETACH: Cell<bool> = const { Cell::new(false) };
    static GLASS_PAINT_DEPTH: Cell<u32> = const { Cell::new(0) };
    static IN_SURFACE_OP: Cell<bool> = const { Cell::new(false) };
}

struct SurfaceOpGuard;

impl SurfaceOpGuard {
    fn try_enter() -> Option<Self> {
        IN_SURFACE_OP.with(|flag| {
            if flag.get() {
                None
            } else {
                flag.set(true);
                Some(Self)
            }
        })
    }
}

impl Drop for SurfaceOpGuard {
    fn drop(&mut self) {
        IN_SURFACE_OP.with(|flag| flag.set(false));
    }
}

fn subclassed_hwnds_lock() -> &'static Mutex<HashSet<isize>> {
    SUBCLASSED_HWNDS.get_or_init(|| Mutex::new(HashSet::new()))
}

fn live_payload_lock() -> &'static RwLock<GlassLivePayload> {
    LIVE_PAYLOAD.get_or_init(|| RwLock::new(GlassLivePayload::default()))
}

fn active_hwnds_lock() -> &'static Mutex<HashSet<isize>> {
    ACTIVE_GLASS_HWNDS.get_or_init(|| Mutex::new(HashSet::new()))
}

fn excluded_hwnds_lock() -> &'static Mutex<HashSet<isize>> {
    EXCLUDED_HWNDS.get_or_init(|| Mutex::new(HashSet::new()))
}

fn sync_msg_id() -> u32 {
    *SYNC_MSG_ID.get_or_init(|| unsafe {
        RegisterWindowMessageW(windows::core::w!("ExplorerTagsGlassSyncMsg"))
    })
}

pub fn current_glass_payload() -> GlassLivePayload {
    live_payload_lock()
        .read()
        .map(|g| g.clone())
        .unwrap_or_default()
}

pub fn current_glass_config() -> GlassConfig {
    current_glass_payload().config
}

pub fn current_glass_areas() -> ExplorerGlassAreas {
    current_glass_config().explorer_areas
}

pub fn is_glass_mode_active() -> bool {
    if is_glass_disabled() {
        return false;
    }
    let payload = current_glass_payload();
    !payload.kill_switch && payload.config.mode == ExplorerBackdropMode::Glass
}

pub fn is_hwnd_under_active_glass(hwnd: HWND) -> bool {
    if !is_glass_mode_active() || hwnd.0.is_null() {
        return false;
    }
    let root = unsafe { GetAncestor(hwnd, GA_ROOT) };
    let target = if root.0.is_null() { hwnd } else { root };
    active_hwnds_lock()
        .lock()
        .map(|set| set.contains(&(target.0 as isize)))
        .unwrap_or(false)
}

pub fn is_current_thread_under_active_glass() -> bool {
    if !is_glass_mode_active() {
        return false;
    }
    GLASS_PAINT_DEPTH.with(|d| d.get() > 0)
        || THREAD_SURFACES.with(|m| m.try_borrow().map(|map| !map.is_empty()).unwrap_or(false))
}

pub fn is_dc_under_active_glass(hdc: HDC) -> bool {
    if !is_glass_mode_active() || hdc.is_invalid() {
        return false;
    }
    let hwnd = unsafe { WindowFromDC(hdc) };
    if !hwnd.0.is_null() {
        is_hwnd_under_active_glass(hwnd)
    } else {
        is_current_thread_under_active_glass()
    }
}

unsafe fn get_window_class(hwnd: HWND) -> String {
    let mut cls = [0u16; 64];
    let len = GetClassNameW(hwnd, &mut cls);
    if len <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&cls[..len as usize])
}

unsafe fn is_explorer_top_window(hwnd: HWND) -> bool {
    if hwnd.0.is_null() {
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
    let cls = get_window_class(hwnd);
    cls == "CabinetWClass" || cls == "ExploreWClass"
}

unsafe extern "system" fn check_excluded_child_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let cls = get_window_class(hwnd);
    if cls == "Control Panel" || cls == "CControlPanelView" {
        let flag = &mut *(lparam.0 as *mut bool);
        *flag = true;
        return BOOL(0);
    }
    BOOL(1)
}

unsafe fn should_exclude_explorer_hwnd(hwnd: HWND) -> bool {
    let cls = get_window_class(hwnd);
    if cls == "#32770" {
        return true;
    }
    let mut is_cpl = false;
    let _ = EnumChildWindows(
        hwnd,
        Some(check_excluded_child_proc),
        LPARAM(&mut is_cpl as *mut bool as isize),
    );
    is_cpl
}

unsafe fn extend_frame_full(hwnd: HWND) {
    enable_target_per_pixel_alpha(hwnd);
}

unsafe fn reset_frame_margins(hwnd: HWND) {
    IN_GLASS_DETACH.with(|f| f.set(true));
    disable_target_per_pixel_alpha(hwnd);
    IN_GLASS_DETACH.with(|f| f.set(false));
}

unsafe fn apply_borderless_glass_style(hwnd: HWND) {
    let key = hwnd.0 as isize;
    let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
    THREAD_SAVED_STYLES.with(|st| {
        if let Ok(mut map) = st.try_borrow_mut() {
            map.entry(key).or_insert(style);
        }
    });
    let strip_mask = (WS_CAPTION.0 | WS_THICKFRAME.0 | WS_BORDER.0) as isize;
    let target_style = style & !strip_mask;
    if target_style != style {
        let _ = SetWindowLongPtrW(hwnd, GWL_STYLE, target_style);
        let _ = SetWindowPos(
            hwnd,
            None,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
        );
    }
}

unsafe fn restore_original_window_style(hwnd: HWND) {
    let key = hwnd.0 as isize;
    let orig = THREAD_SAVED_STYLES
        .with(|st| st.try_borrow_mut().ok().and_then(|mut map| map.remove(&key)));
    if !IsWindow(hwnd).as_bool() {
        return;
    }
    if let Some(orig_style) = orig {
        let cur = GetWindowLongPtrW(hwnd, GWL_STYLE);
        if cur != orig_style {
            let _ = SetWindowLongPtrW(hwnd, GWL_STYLE, orig_style);
            let _ = SetWindowPos(
                hwnd,
                None,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            );
        }
    }
}

unsafe fn sync_caption_overlay_for_hwnd(hwnd: HWND) {
    let key = hwnd.0 as isize;
    if !is_hwnd_under_active_glass(hwnd) || !current_glass_areas().titlebar {
        let removed = THREAD_CAPTION_OVERLAYS
            .with(|m| m.try_borrow_mut().ok().and_then(|mut map| map.remove(&key)));
        if let Some(mut ov) = removed {
            ov.detach();
        }
        let _ = THREAD_CAPTION_STATE
            .with(|m| m.try_borrow_mut().ok().and_then(|mut map| map.remove(&key)));
        return;
    }

    let dpi = match GetDpiForWindow(hwnd) {
        0 => 96,
        d => d,
    };
    let is_max = IsZoomed(hwnd).as_bool();
    let is_dark = detect_system_theme("auto").is_dark;
    let corner_dip = current_glass_config().corner_radius;

    let (hovered, pressed, is_active) = THREAD_CAPTION_STATE.with(|st| {
        st.try_borrow()
            .ok()
            .and_then(|map| map.get(&key).copied())
            .unwrap_or_else(|| {
                let fg = GetForegroundWindow() == hwnd;
                (CaptionButton::None, CaptionButton::None, fg)
            })
    });

    THREAD_CAPTION_OVERLAYS.with(|m| {
        let Ok(mut map) = m.try_borrow_mut() else {
            return;
        };
        if !map.contains_key(&key) {
            if let Some(ov) = CaptionOverlayChild::attach(hwnd) {
                map.insert(key, ov);
            }
        }
        if let Some(ov) = map.get_mut(&key) {
            ov.sync(
                hwnd,
                dpi,
                hovered,
                pressed,
                is_max,
                is_active,
                is_dark,
                corner_dip,
            );
        }
    });
}

unsafe fn update_caption_overlay_only(hwnd: HWND) {
    let Some(_op_guard) = SurfaceOpGuard::try_enter() else {
        return;
    };
    sync_caption_overlay_for_hwnd(hwnd);
}

unsafe fn move_caption_overlay_fast(hwnd: HWND, win_left: i32, win_top: i32, win_width: i32) {
    if !is_hwnd_under_active_glass(hwnd) || !current_glass_areas().titlebar {
        return;
    }
    if !explorer_glass_core::is_thread_per_monitor_v2() {
        sync_caption_overlay_for_hwnd(hwnd);
        return;
    }
    let key = hwnd.0 as isize;
    let (inset_x, inset_y) = THREAD_SURFACES
        .with(|m| {
            m.try_borrow()
                .ok()
                .and_then(|map| map.get(&key).map(|s| s.frame_insets()))
        })
        .unwrap_or((0, 0));
    let frame_left = win_left + inset_x;
    let frame_top = win_top + inset_y;
    let frame_width = (win_width - inset_x * 2).max(1);
    let dpi = match GetDpiForWindow(hwnd) {
        0 => 96,
        d => d,
    };
    let is_max = IsZoomed(hwnd).as_bool();
    THREAD_CAPTION_OVERLAYS.with(|m| {
        if let Ok(mut map) = m.try_borrow_mut() {
            if let Some(ov) = map.get_mut(&key) {
                ov.move_fast(frame_left, frame_top, frame_width, dpi, is_max);
            }
        }
    });
}

unsafe fn is_glass_child_class(cls: &str) -> bool {
    matches!(
        cls,
        "UIRibbonWorkPane"
            | "UIRibbonCommandBarDock"
            | "UIRibbonCommandBar"
            | "NUIPane"
            | "NetUIHWND"
            | "WorkerW"
            | "ReBarWindow32"
            | "TravelBand"
            | "UpBand"
            | "Address Band Root"
            | "Breadcrumb Parent"
            | "UniversalSearchBand"
            | "Search Box"
            | "SearchEditBoxWrapperClass"
            | "ToolbarWindow32"
            | "Edit"
            | "SysHeader32"
            | "SysTreeView32"
    )
}

unsafe extern "system" fn child_glass_subclass_proc(
    hwnd: HWND,
    umsg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _uid: usize,
    ref_data: usize,
) -> LRESULT {
    guard_hook(
        "child_glass_subclass",
        || {
            if umsg == WM_NCDESTROY {
                let key = hwnd.0 as isize;
                THREAD_CHILD_SUBCLASSES.with(|m| {
                    if let Ok(mut map) = m.try_borrow_mut() {
                        if let Some(set) = map.get_mut(&(ref_data as isize)) {
                            set.remove(&key);
                        }
                    }
                });
                let _ = RemoveWindowSubclass(hwnd, Some(child_glass_subclass_proc), CHILD_SUBCLASS_ID);
                return DefSubclassProc(hwnd, umsg, wparam, lparam);
            }

            if is_hwnd_under_active_glass(hwnd) {
                let cls = get_window_class(hwnd);
                if umsg == WM_NCHITTEST && current_glass_areas().titlebar {
                    let root = GetAncestor(hwnd, GA_ROOT);
                    let target = if root.0.is_null() { hwnd } else { root };
                    let dpi = match GetDpiForWindow(target) {
                        0 => 96,
                        d => d,
                    };
                    let sx = (lparam.0 & 0xFFFF) as i16 as i32;
                    let sy = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                    if let Some(ht) = crate::titlebar_glass::hit_test_borderless_window(
                        target,
                        POINT { x: sx, y: sy },
                        dpi,
                    ) {
                        if crate::titlebar_glass::is_resize_hit_test(ht)
                            || matches!(
                                cls.as_str(),
                                "UIRibbonCommandBarDock"
                                    | "UIRibbonCommandBar"
                                    | "UIRibbonWorkPane"
                                    | "NUIPane"
                                    | "NetUIHWND"
                            )
                        {
                            return LRESULT(HTTRANSPARENT as isize);
                        }
                    }
                }
                if umsg == WM_ERASEBKGND && wparam.0 != 0 {
                    if cls == "SysTreeView32" {
                        return LRESULT(1);
                    }
                    if is_glass_child_class(&cls) {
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
                if current_glass_areas().scrollbars
                    && matches!(
                        umsg,
                        WM_NCPAINT | WM_VSCROLL | WM_HSCROLL | WM_MOUSEWHEEL | WM_NCMOUSEMOVE | WM_NCMOUSELEAVE
                    )
                    && cls == "SysTreeView32"
                {
                    let dpi = match GetDpiForWindow(hwnd) {
                        0 => 96,
                        d => d,
                    };
                    let is_dark = detect_system_theme("auto").is_dark;
                    if umsg == WM_NCPAINT {
                        let _ = crate::scrollbar_glass::draw_window_nc_scrollbars(hwnd, dpi, is_dark);
                        return LRESULT(0);
                    }
                    let res = DefSubclassProc(hwnd, umsg, wparam, lparam);
                    let _ = crate::scrollbar_glass::draw_window_nc_scrollbars(hwnd, dpi, is_dark);
                    return res;
                }
            }

            DefSubclassProc(hwnd, umsg, wparam, lparam)
        },
        || DefSubclassProc(hwnd, umsg, wparam, lparam),
    )
}

unsafe extern "system" fn enum_attach_child_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let root_key = lparam.0 as isize;
    let key = hwnd.0 as isize;
    let already = THREAD_CHILD_SUBCLASSES.with(|m| {
        m.try_borrow()
            .ok()
            .and_then(|map| map.get(&root_key).map(|s| s.contains(&key)))
            .unwrap_or(false)
    });
    if !already
        && SetWindowSubclass(
            hwnd,
            Some(child_glass_subclass_proc),
            CHILD_SUBCLASS_ID,
            root_key as usize,
        )
        .as_bool()
    {
        THREAD_CHILD_SUBCLASSES.with(|m| {
            if let Ok(mut map) = m.try_borrow_mut() {
                map.entry(root_key).or_default().insert(key);
            }
        });
    }
    BOOL(1)
}

unsafe fn attach_child_subclasses(root_hwnd: HWND) {
    let _ = EnumChildWindows(
        root_hwnd,
        Some(enum_attach_child_proc),
        LPARAM(root_hwnd.0 as isize),
    );
}

unsafe fn detach_child_subclasses(root_key: isize) {
    let removed = THREAD_CHILD_SUBCLASSES
        .with(|m| m.try_borrow_mut().ok().and_then(|mut map| map.remove(&root_key)));
    if let Some(set) = removed {
        for raw in set {
            let child = HWND(raw as *mut c_void);
            if windows::Win32::UI::WindowsAndMessaging::IsWindow(child).as_bool() {
                let _ = RemoveWindowSubclass(child, Some(child_glass_subclass_proc), CHILD_SUBCLASS_ID);
            }
        }
    }
}

unsafe fn sync_surface_on_ui_thread(hwnd: HWND) {
    let Some(_op_guard) = SurfaceOpGuard::try_enter() else {
        return;
    };
    let key = hwnd.0 as isize;
    let excluded = should_exclude_explorer_hwnd(hwnd);
    if let Ok(mut set) = excluded_hwnds_lock().lock() {
        if excluded {
            set.insert(key);
        } else {
            set.remove(&key);
        }
    }
    let active = is_glass_mode_active() && !excluded;

    if !active {
        let _ = KillTimer(hwnd, ZSYNC_TIMER_ID);
        if let Ok(mut set) = active_hwnds_lock().lock() {
            set.remove(&key);
        }
        let removed = THREAD_SURFACES
            .with(|map| map.try_borrow_mut().ok().and_then(|mut m| m.remove(&key)));
        let _ = THREAD_APPLIED_STATE
            .with(|map| map.try_borrow_mut().ok().and_then(|mut m| m.remove(&key)));
        if let Some(mut surf) = removed {
            detach_child_subclasses(key);
            IN_GLASS_DETACH.with(|f| f.set(true));
            THREAD_GFX_CTX.with(|ctx_cell| {
                if let Ok(ctx_ref) = ctx_cell.try_borrow() {
                    if let Some(ctx) = ctx_ref.as_ref() {
                        surf.detach(ctx);
                    }
                }
            });
            let cap_removed = THREAD_CAPTION_OVERLAYS
                .with(|m| m.try_borrow_mut().ok().and_then(|mut map| map.remove(&key)));
            if let Some(mut ov) = cap_removed {
                ov.detach();
            }
            let _ = THREAD_CAPTION_STATE
                .with(|m| m.try_borrow_mut().ok().and_then(|mut map| map.remove(&key)));
            IN_GLASS_DETACH.with(|f| f.set(false));
            restore_original_window_style(hwnd);
            reset_frame_margins(hwnd);
            let _ = RedrawWindow(hwnd, None, None, RDW_FRAME | RDW_INVALIDATE | RDW_ALLCHILDREN);
        }
        return;
    }

    let payload = current_glass_payload();
    crate::gdi_alpha::ensure_lazy_iat_hooks_installed();
    if payload.diag_seq > 0 {
        crate::glass_diag::trigger_diag_capture(payload.diag_seq, hwnd);
    }
    let is_dark = detect_system_theme("auto").is_dark;
    let style = payload.config.surface_style_for_theme(is_dark);

    let exists = THREAD_SURFACES
        .with(|map_cell| map_cell.try_borrow().map(|m| m.contains_key(&key)).unwrap_or(false));
    if !exists && (!IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool()) {
        return;
    }

    apply_borderless_glass_style(hwnd);

    THREAD_GFX_CTX.with(|ctx_cell| {
        if let Ok(mut ctx_mut) = ctx_cell.try_borrow_mut() {
            if ctx_mut.is_none() {
                if let Ok(ctx) = GlassGraphicsContext::new() {
                    *ctx_mut = Some(ctx);
                }
            }
        }
        let Ok(ctx_ref) = ctx_cell.try_borrow() else {
            return;
        };
        let Some(ctx) = ctx_ref.as_ref() else {
            return;
        };

        let exists = THREAD_SURFACES
            .with(|map_cell| map_cell.try_borrow().map(|m| m.contains_key(&key)).unwrap_or(false));

        if exists {
            let already_applied = THREAD_APPLIED_STATE.with(|st| {
                st.try_borrow()
                    .map(|m| m.get(&key).copied() == Some((payload.revision, is_dark)))
                    .unwrap_or(false)
            });
            if !already_applied {
                extend_frame_full(hwnd);
                THREAD_SURFACES.with(|map_cell| {
                    if let Ok(mut map) = map_cell.try_borrow_mut() {
                        if let Some(surf) = map.get_mut(&key) {
                            let _ = surf.apply_style(ctx, &style, Some(150));
                            let _ = surf.sync_window_geometry_opts(ctx, hwnd, true, false);
                        }
                    }
                });
                THREAD_APPLIED_STATE.with(|st| {
                    if let Ok(mut m) = st.try_borrow_mut() {
                        m.insert(key, (payload.revision, is_dark));
                    }
                });
            }
            sync_caption_overlay_for_hwnd(hwnd);
            attach_child_subclasses(hwnd);
        } else if let Ok(surf) = GlassSurface::attach(ctx, hwnd, &payload.capability, &style) {
            THREAD_SURFACES.with(|map_cell| {
                if let Ok(mut map) = map_cell.try_borrow_mut() {
                    map.insert(key, surf);
                }
            });
            THREAD_APPLIED_STATE.with(|st| {
                if let Ok(mut m) = st.try_borrow_mut() {
                    m.insert(key, (payload.revision, is_dark));
                }
            });
            if let Ok(mut set) = active_hwnds_lock().lock() {
                set.insert(key);
            }
            sync_caption_overlay_for_hwnd(hwnd);
            attach_child_subclasses(hwnd);
            let _ = SetTimer(hwnd, ZSYNC_TIMER_ID, 250, None);
            let _ = RedrawWindow(hwnd, None, None, RDW_FRAME | RDW_INVALIDATE | RDW_ALLCHILDREN);
        }
    });
}

unsafe fn ensure_attached_if_visible(hwnd: HWND) {
    if !is_glass_mode_active() {
        return;
    }
    let key = hwnd.0 as isize;
    let has_surface = THREAD_SURFACES
        .with(|m| m.try_borrow().map(|map| map.contains_key(&key)).unwrap_or(true));
    if !has_surface && IsWindowVisible(hwnd).as_bool() && !IsIconic(hwnd).as_bool() {
        sync_surface_on_ui_thread(hwnd);
    }
}

unsafe fn with_surface_mut<F: FnOnce(&GlassGraphicsContext, &mut GlassSurface)>(key: isize, f: F) {
    let Some(_op_guard) = SurfaceOpGuard::try_enter() else {
        return;
    };
    THREAD_GFX_CTX.with(|ctx_cell| {
        let Ok(ctx_ref) = ctx_cell.try_borrow() else {
            return;
        };
        let Some(ctx) = ctx_ref.as_ref() else {
            return;
        };
        THREAD_SURFACES.with(|map_cell| {
            let Ok(mut map) = map_cell.try_borrow_mut() else {
                return;
            };
            if let Some(surf) = map.get_mut(&key) {
                f(ctx, surf);
            }
        });
    });
}

unsafe extern "system" fn explorer_glass_subclass_proc(
    hwnd: HWND,
    umsg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _uid: usize,
    _ref_data: usize,
) -> LRESULT {
    guard_hook(
        "explorer_glass_subclass",
        || {
            let key = hwnd.0 as isize;
            if umsg == sync_msg_id() {
                sync_surface_on_ui_thread(hwnd);
                return LRESULT(0);
            }

            if umsg == WM_KEYDOWN && wparam.0 == 'G' as usize {
                let ctrl = GetAsyncKeyState(VK_CONTROL.0 as i32) < 0;
                let alt = GetAsyncKeyState(VK_MENU.0 as i32) < 0;
                let shift = GetAsyncKeyState(VK_SHIFT.0 as i32) < 0;
                if ctrl && alt && shift {
                    trigger_kill_switch("Ctrl+Alt+Shift+G hotkey");
                    sync_surface_on_ui_thread(hwnd);
                }
            }

            if umsg == WM_ERASEBKGND && wparam.0 != 0 {
                if is_hwnd_under_active_glass(hwnd) {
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

            if umsg == WM_NCPAINT && is_hwnd_under_active_glass(hwnd) && current_glass_areas().titlebar {
                return LRESULT(0);
            }

            if umsg == WM_GETMINMAXINFO && lparam.0 != 0 && is_hwnd_under_active_glass(hwnd) {
                let mmi = &mut *(lparam.0 as *mut MINMAXINFO);
                let hmon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
                let mut mi = MONITORINFO {
                    cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                    ..Default::default()
                };
                if GetMonitorInfoW(hmon, &mut mi).as_bool() {
                    mmi.ptMaxPosition.x = mi.rcWork.left - mi.rcMonitor.left;
                    mmi.ptMaxPosition.y = mi.rcWork.top - mi.rcMonitor.top;
                    mmi.ptMaxSize.x = mi.rcWork.right - mi.rcWork.left;
                    mmi.ptMaxSize.y = mi.rcWork.bottom - mi.rcWork.top;
                    mmi.ptMaxTrackSize.x = mmi.ptMaxTrackSize.x.max(mmi.ptMaxSize.x + 32);
                    mmi.ptMaxTrackSize.y = mmi.ptMaxTrackSize.y.max(mmi.ptMaxSize.y + 32);
                    mmi.ptMinTrackSize.x = 480;
                    mmi.ptMinTrackSize.y = 340;
                    return LRESULT(0);
                }
            }

            if umsg == WM_NCHITTEST && is_hwnd_under_active_glass(hwnd) && current_glass_areas().titlebar {
                let dpi = match GetDpiForWindow(hwnd) {
                    0 => 96,
                    d => d,
                };
                let sx = (lparam.0 & 0xFFFF) as i16 as i32;
                let sy = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                if let Some(ht) = crate::titlebar_glass::hit_test_borderless_window(
                    hwnd,
                    POINT { x: sx, y: sy },
                    dpi,
                ) {
                    return LRESULT(ht);
                }
            }

            if umsg == WM_SETCURSOR && is_hwnd_under_active_glass(hwnd) && current_glass_areas().titlebar {
                let ht = (lparam.0 & 0xFFFF) as i16 as isize;
                if let Some(idc) = crate::titlebar_glass::cursor_for_resize_hit_test(ht) {
                    if let Ok(cur) = LoadCursorW(None, idc) {
                        SetCursor(cur);
                        return LRESULT(1);
                    }
                }
            }

            if umsg == WM_NCMOUSEMOVE && is_hwnd_under_active_glass(hwnd) && current_glass_areas().titlebar {
                let next_hover = crate::titlebar_glass::button_from_hit_test(wparam.0 as isize);
                let mut changed = false;
                THREAD_CAPTION_STATE.with(|st| {
                    if let Ok(mut map) = st.try_borrow_mut() {
                        let entry = map
                            .entry(key)
                            .or_insert((CaptionButton::None, CaptionButton::None, true));
                        if entry.0 != next_hover {
                            entry.0 = next_hover;
                            changed = true;
                        }
                    }
                });
                if next_hover != CaptionButton::None {
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_NONCLIENT | TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    let _ = TrackMouseEvent(&mut tme);
                }
                if changed {
                    update_caption_overlay_only(hwnd);
                }
                return LRESULT(0);
            } else if umsg == WM_NCMOUSELEAVE && is_hwnd_under_active_glass(hwnd) {
                let mut changed = false;
                THREAD_CAPTION_STATE.with(|st| {
                    if let Ok(mut map) = st.try_borrow_mut() {
                        if let Some(entry) = map.get_mut(&key) {
                            if entry.0 != CaptionButton::None || entry.1 != CaptionButton::None {
                                entry.0 = CaptionButton::None;
                                entry.1 = CaptionButton::None;
                                changed = true;
                            }
                        }
                    }
                });
                if changed {
                    update_caption_overlay_only(hwnd);
                }
                return LRESULT(0);
            } else if umsg == WM_NCLBUTTONDOWN
                && is_hwnd_under_active_glass(hwnd)
                && current_glass_areas().titlebar
            {
                let ht = wparam.0 as isize;
                if crate::titlebar_glass::is_resize_hit_test(ht) && !IsZoomed(hwnd).as_bool() {
                    let mut start_rc = RECT::default();
                    let mut start_pt = POINT::default();
                    if GetWindowRect(hwnd, &mut start_rc).is_ok()
                        && GetCursorPos(&mut start_pt).is_ok()
                    {
                        THREAD_LIVE_RESIZE.with(|st| {
                            if let Ok(mut slot) = st.try_borrow_mut() {
                                *slot = Some(LiveResizeState {
                                    hwnd_raw: key,
                                    hit_test: ht as u32,
                                    start_pt,
                                    start_rc,
                                });
                            }
                        });
                        with_surface_mut(key, |ctx, surf| {
                            let _ = surf.set_live_resize(ctx, true);
                        });
                        let _ = SetCapture(hwnd);
                        return LRESULT(0);
                    }
                }
                let btn = crate::titlebar_glass::button_from_hit_test(ht);
                if btn != CaptionButton::None {
                    THREAD_CAPTION_STATE.with(|st| {
                        if let Ok(mut map) = st.try_borrow_mut() {
                            let entry = map
                                .entry(key)
                                .or_insert((btn, btn, true));
                            entry.0 = btn;
                            entry.1 = btn;
                        }
                    });
                    update_caption_overlay_only(hwnd);
                    return LRESULT(0);
                }
                if ht == HTCAPTION as isize && !IsZoomed(hwnd).as_bool() {
                    let _ = ReleaseCapture();
                    let _ = SendMessageW(hwnd, WM_SYSCOMMAND, WPARAM((SC_MOVE | 0x0002) as usize), lparam);
                    return LRESULT(0);
                }
                return LRESULT(0);
            } else if umsg == WM_NCLBUTTONDBLCLK
                && is_hwnd_under_active_glass(hwnd)
                && current_glass_areas().titlebar
            {
                if wparam.0 as isize == HTCAPTION as isize {
                    let cmd = if IsZoomed(hwnd).as_bool() {
                        SC_RESTORE
                    } else {
                        SC_MAXIMIZE
                    };
                    let _ = PostMessageW(hwnd, WM_SYSCOMMAND, WPARAM(cmd as usize), LPARAM(0));
                }
                return LRESULT(0);
            } else if umsg == WM_NCLBUTTONUP
                && is_hwnd_under_active_glass(hwnd)
                && current_glass_areas().titlebar
            {
                let up_btn = crate::titlebar_glass::button_from_hit_test(wparam.0 as isize);
                let mut was_pressed = CaptionButton::None;
                THREAD_CAPTION_STATE.with(|st| {
                    if let Ok(mut map) = st.try_borrow_mut() {
                        if let Some(entry) = map.get_mut(&key) {
                            was_pressed = entry.1;
                            entry.1 = CaptionButton::None;
                        }
                    }
                });
                if was_pressed != CaptionButton::None {
                    update_caption_overlay_only(hwnd);
                    if up_btn == was_pressed {
                        let cmd = match up_btn {
                            CaptionButton::Minimize => Some(SC_MINIMIZE),
                            CaptionButton::Maximize => Some(if IsZoomed(hwnd).as_bool() {
                                SC_RESTORE
                            } else {
                                SC_MAXIMIZE
                            }),
                            CaptionButton::Close => Some(SC_CLOSE),
                            CaptionButton::None => None,
                        };
                        if let Some(sc) = cmd {
                            let _ = PostMessageW(hwnd, WM_SYSCOMMAND, WPARAM(sc as usize), LPARAM(0));
                        }
                    }
                }
                return LRESULT(0);
            } else if (umsg == WM_NCRBUTTONDOWN || umsg == WM_NCRBUTTONDBLCLK)
                && is_hwnd_under_active_glass(hwnd)
                && current_glass_areas().titlebar
            {
                return LRESULT(0);
            } else if umsg == WM_NCRBUTTONUP
                && is_hwnd_under_active_glass(hwnd)
                && current_glass_areas().titlebar
            {
                if wparam.0 as isize == HTCAPTION as isize {
                    let hmenu = GetSystemMenu(hwnd, false);
                    if !hmenu.is_invalid() {
                        let sx = (lparam.0 & 0xFFFF) as i16 as i32;
                        let sy = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                        let cmd = TrackPopupMenu(
                            hmenu,
                            TPM_RETURNCMD | TPM_RIGHTBUTTON,
                            sx,
                            sy,
                            0,
                            hwnd,
                            None,
                        );
                        if cmd.0 > 0 {
                            let _ = PostMessageW(hwnd, WM_SYSCOMMAND, WPARAM(cmd.0 as usize), LPARAM(0));
                        }
                    }
                }
                return LRESULT(0);
            } else if umsg == WM_NCACTIVATE && is_hwnd_under_active_glass(hwnd) {
                let is_active = wparam.0 != 0;
                THREAD_CAPTION_STATE.with(|st| {
                    if let Ok(mut map) = st.try_borrow_mut() {
                        let entry = map
                            .entry(key)
                            .or_insert((CaptionButton::None, CaptionButton::None, is_active));
                        entry.2 = is_active;
                    }
                });
                update_caption_overlay_only(hwnd);
                return DefSubclassProc(hwnd, umsg, wparam, LPARAM(-1));
            }

            if umsg == WM_MOUSEMOVE {
                let active_rs = THREAD_LIVE_RESIZE.with(|st| {
                    st.try_borrow()
                        .ok()
                        .and_then(|s| (*s).filter(|r| r.hwnd_raw == key))
                });
                if let Some(rs) = active_rs {
                    let mut cur_pt = POINT::default();
                    if GetCursorPos(&mut cur_pt).is_ok() {
                        let next_rc = crate::titlebar_glass::compute_resized_rect(
                            rs.start_rc,
                            rs.start_pt,
                            cur_pt,
                            rs.hit_test,
                            480,
                            340,
                        );
                        let nw = (next_rc.right - next_rc.left).max(480);
                        let nh = (next_rc.bottom - next_rc.top).max(340);
                        let _ = SetWindowPos(
                            hwnd,
                            None,
                            next_rc.left,
                            next_rc.top,
                            nw,
                            nh,
                            SWP_NOZORDER | SWP_NOACTIVATE,
                        );
                        with_surface_mut(key, |ctx, surf| {
                            let _ = surf.sync_bounds_fast(ctx, (next_rc.left, next_rc.top), (nw, nh));
                        });
                        move_caption_overlay_fast(hwnd, next_rc.left, next_rc.top, nw);
                    }
                    return LRESULT(0);
                }
            } else if umsg == WM_LBUTTONUP || umsg == WM_CAPTURECHANGED {
                let ended = THREAD_LIVE_RESIZE.with(|st| {
                    st.try_borrow_mut()
                        .ok()
                        .and_then(|mut s| s.take().filter(|r| r.hwnd_raw == key))
                });
                if ended.is_some() {
                    if umsg == WM_LBUTTONUP {
                        let _ = ReleaseCapture();
                    }
                    with_surface_mut(key, |ctx, surf| {
                        let _ = surf.set_live_resize(ctx, false);
                        let _ = surf.sync_window_geometry_opts(ctx, hwnd, true, false);
                    });
                    sync_caption_overlay_for_hwnd(hwnd);
                    return LRESULT(0);
                }
            }

            if umsg == WM_ENTERSIZEMOVE {
                // Keep 1px rim visible while dragging; live resize hides rim via THREAD_LIVE_RESIZE.
            } else if umsg == WM_WINDOWPOSCHANGING && lparam.0 != 0 {
                let wp = &*(lparam.0 as *const WINDOWPOS);
                let moved = (wp.flags & SWP_NOMOVE).0 == 0;
                let sized = (wp.flags & SWP_NOSIZE).0 == 0;
                if moved && sized {
                    with_surface_mut(key, |ctx, surf| {
                        let _ = surf.sync_bounds_fast(ctx, (wp.x, wp.y), (wp.cx, wp.cy));
                    });
                    move_caption_overlay_fast(hwnd, wp.x, wp.y, wp.cx);
                } else if sized {
                    let mut wr = RECT::default();
                    if GetWindowRect(hwnd, &mut wr).is_ok() {
                        with_surface_mut(key, |ctx, surf| {
                            let _ = surf.sync_bounds_fast(ctx, (wr.left, wr.top), (wp.cx, wp.cy));
                        });
                        move_caption_overlay_fast(hwnd, wr.left, wr.top, wp.cx);
                    }
                } else if moved {
                    with_surface_mut(key, |ctx, surf| {
                        let _ = surf.sync_position_fast(ctx, (wp.x, wp.y));
                    });
                    let mut wr = RECT::default();
                    if GetWindowRect(hwnd, &mut wr).is_ok() {
                        move_caption_overlay_fast(hwnd, wp.x, wp.y, wr.right - wr.left);
                    }
                }
            } else if umsg == WM_WINDOWPOSCHANGED && lparam.0 != 0 {
                let wp = &*(lparam.0 as *const WINDOWPOS);
                let size_or_vis = (wp.flags & SWP_NOSIZE).0 == 0
                    || (wp.flags & SWP_SHOWWINDOW).0 != 0
                    || (wp.flags & SWP_HIDEWINDOW).0 != 0;
                if size_or_vis {
                    ensure_attached_if_visible(hwnd);
                }
                let z_changed = (wp.flags & SWP_NOZORDER).0 == 0;
                if size_or_vis {
                    with_surface_mut(key, |ctx, surf| {
                        let _ = surf.sync_window_geometry_opts(ctx, hwnd, true, false);
                    });
                    sync_caption_overlay_for_hwnd(hwnd);
                } else {
                    if (wp.flags & SWP_NOMOVE).0 == 0 {
                        with_surface_mut(key, |ctx, surf| {
                            let _ = surf.sync_position_fast(ctx, (wp.x, wp.y));
                        });
                        let mut wr = RECT::default();
                        if GetWindowRect(hwnd, &mut wr).is_ok() {
                            move_caption_overlay_fast(hwnd, wp.x, wp.y, wr.right - wr.left);
                        }
                    }
                    if z_changed {
                        with_surface_mut(key, |ctx, surf| {
                            let _ = surf.ensure_z_order(ctx);
                        });
                    }
                }
            } else if umsg == WM_MOVE {
                let mut wr = RECT::default();
                if GetWindowRect(hwnd, &mut wr).is_ok() {
                    with_surface_mut(key, |ctx, surf| {
                        let _ = surf.sync_position_fast(ctx, (wr.left, wr.top));
                    });
                    move_caption_overlay_fast(hwnd, wr.left, wr.top, wr.right - wr.left);
                }
            } else if umsg == WM_EXITSIZEMOVE {
                with_surface_mut(key, |ctx, surf| {
                    let _ = surf.set_live_resize(ctx, false);
                    let _ = surf.sync_window_geometry_opts(ctx, hwnd, true, false);
                });
                sync_caption_overlay_for_hwnd(hwnd);
            } else if umsg == WM_ACTIVATE {
                let is_active = (wparam.0 & 0xFFFF) != 0;
                if is_active {
                    ensure_attached_if_visible(hwnd);
                }
                THREAD_CAPTION_STATE.with(|st| {
                    if let Ok(mut map) = st.try_borrow_mut() {
                        let entry = map
                            .entry(key)
                            .or_insert((CaptionButton::None, CaptionButton::None, is_active));
                        entry.2 = is_active;
                    }
                });
                with_surface_mut(key, |ctx, surf| {
                    let _ = surf.ensure_z_order(ctx);
                });
                sync_caption_overlay_for_hwnd(hwnd);
            } else if umsg == WM_TIMER && wparam.0 == ZSYNC_TIMER_ID {
                crate::glass_diag::flush_if_expired();
                crate::gdi_alpha::ensure_lazy_iat_hooks_installed();
                attach_child_subclasses(hwnd);
                with_surface_mut(key, |ctx, surf| {
                    let _ = surf.ensure_z_order(ctx);
                });
                sync_caption_overlay_for_hwnd(hwnd);
                return LRESULT(0);
            } else if umsg == WM_DPICHANGED {
                let res = DefSubclassProc(hwnd, umsg, wparam, lparam);
                with_surface_mut(key, |ctx, surf| {
                    let _ = surf.refresh_wallpaper(ctx);
                    let _ = surf.sync_window_geometry_opts(ctx, hwnd, true, true);
                });
                sync_caption_overlay_for_hwnd(hwnd);
                return res;
            } else if umsg == WM_SIZE
                || umsg == WM_DISPLAYCHANGE
                || umsg == WM_SHOWWINDOW
            {
                if umsg == WM_SHOWWINDOW && wparam.0 != 0 && is_glass_mode_active() {
                    let has_surface = THREAD_SURFACES
                        .with(|m| m.try_borrow().map(|map| map.contains_key(&key)).unwrap_or(true));
                    if !has_surface {
                        let _ = PostMessageW(hwnd, sync_msg_id(), WPARAM(0), LPARAM(0));
                    }
                }
                let refresh_monitors = umsg == WM_DISPLAYCHANGE;
                let refresh_z = umsg == WM_SHOWWINDOW || umsg == WM_DISPLAYCHANGE;
                with_surface_mut(key, |ctx, surf| {
                    if refresh_monitors {
                        let _ = surf.refresh_wallpaper(ctx);
                    }
                    let _ = surf.sync_window_geometry_opts(ctx, hwnd, refresh_z, refresh_monitors);
                });
                sync_caption_overlay_for_hwnd(hwnd);
            } else if umsg == WM_THEMECHANGED
                || umsg == WM_SETTINGCHANGE
                || umsg == WM_DWMCOMPOSITIONCHANGED
            {
                if umsg == WM_SETTINGCHANGE {
                    with_surface_mut(key, |ctx, surf| {
                        let _ = surf.refresh_wallpaper(ctx);
                    });
                }
                THREAD_APPLIED_STATE.with(|st| {
                    if let Ok(mut m) = st.try_borrow_mut() {
                        m.remove(&key);
                    }
                });
                sync_surface_on_ui_thread(hwnd);
            } else if umsg == WM_DESTROY {
                let _ = THREAD_LIVE_RESIZE.with(|st| {
                    st.try_borrow_mut()
                        .ok()
                        .and_then(|mut s| s.take().filter(|r| r.hwnd_raw == key))
                });
                let cap_removed = THREAD_CAPTION_OVERLAYS
                    .with(|m| m.try_borrow_mut().ok().and_then(|mut map| map.remove(&key)));
                if let Some(mut ov) = cap_removed {
                    ov.detach();
                }
            } else if umsg == WM_NCDESTROY {
                let _ = KillTimer(hwnd, ZSYNC_TIMER_ID);
                let _ = THREAD_LIVE_RESIZE.with(|st| {
                    st.try_borrow_mut()
                        .ok()
                        .and_then(|mut s| s.take().filter(|r| r.hwnd_raw == key))
                });
                detach_child_subclasses(key);
                let _ = THREAD_SAVED_STYLES
                    .with(|st| st.try_borrow_mut().ok().and_then(|mut map| map.remove(&key)));
                let removed = THREAD_SURFACES
                    .with(|map| map.try_borrow_mut().ok().and_then(|mut m| m.remove(&key)));
                let _ = THREAD_APPLIED_STATE
                    .with(|map| map.try_borrow_mut().ok().and_then(|mut m| m.remove(&key)));
                if let Some(mut surf) = removed {
                    let mut detached = false;
                    THREAD_GFX_CTX.with(|ctx_cell| {
                        if let Ok(ctx_ref) = ctx_cell.try_borrow() {
                            if let Some(ctx) = ctx_ref.as_ref() {
                                surf.detach_on_destroy(ctx);
                                detached = true;
                            }
                        }
                    });
                    if !detached {
                        surf.mark_target_destroyed();
                    }
                }
                let cap_removed = THREAD_CAPTION_OVERLAYS
                    .with(|m| m.try_borrow_mut().ok().and_then(|mut map| map.remove(&key)));
                if let Some(mut ov) = cap_removed {
                    ov.detach();
                }
                let _ = THREAD_CAPTION_STATE
                    .with(|m| m.try_borrow_mut().ok().and_then(|mut map| map.remove(&key)));
                if let Ok(mut set) = excluded_hwnds_lock().lock() {
                    set.remove(&key);
                }
                if let Ok(mut set) = active_hwnds_lock().lock() {
                    set.remove(&key);
                }
                if let Ok(mut set) = subclassed_hwnds_lock().lock() {
                    set.remove(&key);
                }
                let _ = RemoveWindowSubclass(hwnd, Some(explorer_glass_subclass_proc), SUBCLASS_ID);
            }

            DefSubclassProc(hwnd, umsg, wparam, lparam)
        },
        || DefSubclassProc(hwnd, umsg, wparam, lparam),
    )
}

unsafe extern "system" fn one_shot_callwnd_hook(
    code: i32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if code >= 0 && lparam.0 != 0 {
        let cwp = &*(lparam.0 as *const CWPSTRUCT);
        if cwp.message == sync_msg_id() {
            let key = cwp.hwnd.0 as isize;
            let already = subclassed_hwnds_lock()
                .lock()
                .map(|s| s.contains(&key))
                .unwrap_or(false);
            if !already {
                let _ =
                    SetWindowSubclass(cwp.hwnd, Some(explorer_glass_subclass_proc), SUBCLASS_ID, 0);
                if let Ok(mut set) = subclassed_hwnds_lock().lock() {
                    set.insert(key);
                }
            }
        }
    }
    CallNextHookEx(HHOOK::default(), code, wparam, lparam)
}

unsafe fn dispatch_sync_to_hwnd(hwnd: HWND, force_sync: bool) {
    let key = hwnd.0 as isize;
    let already_subclassed = subclassed_hwnds_lock()
        .lock()
        .map(|s| s.contains(&key))
        .unwrap_or(false);

    let needs_attach = is_glass_mode_active()
        && IsWindowVisible(hwnd).as_bool()
        && !IsIconic(hwnd).as_bool()
        && !active_hwnds_lock().lock().map(|s| s.contains(&key)).unwrap_or(true)
        && !excluded_hwnds_lock().lock().map(|s| s.contains(&key)).unwrap_or(false);

    if already_subclassed && !force_sync && !needs_attach {
        return;
    }

    let msg = sync_msg_id();
    if already_subclassed {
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

    if let Ok(hook) = SetWindowsHookExW(WH_CALLWNDPROC, Some(one_shot_callwnd_hook), None, tid) {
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

unsafe extern "system" fn enum_sync_explorer_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    if is_explorer_top_window(hwnd) {
        let force_sync = lparam.0 != 0;
        dispatch_sync_to_hwnd(hwnd, force_sync);
    }
    BOOL(1)
}

pub fn sync_all_explorer_windows(force_sync: bool) {
    unsafe {
        let _ = EnumWindows(
            Some(enum_sync_explorer_proc),
            LPARAM(if force_sync { 1 } else { 0 }),
        );
    }
}

unsafe extern "system" fn dwm_extend_frame_hook(
    hwnd: HWND,
    p_mar_inset: *const MARGINS,
) -> HRESULT {
    guard_hook(
        "DwmExtendFrameIntoClientArea",
        || {
            if !IN_GLASS_DETACH.with(|f| f.get())
                && !p_mar_inset.is_null()
                && is_hwnd_under_active_glass(hwnd)
            {
                let mar = *p_mar_inset;
                let clear_all = current_glass_areas().titlebar
                    && (mar.cxLeftWidth != 0
                        || mar.cxRightWidth != 0
                        || mar.cyTopHeight != 0
                        || mar.cyBottomHeight != 0);
                if clear_all
                    || mar.cxLeftWidth < 0
                    || mar.cxRightWidth < 0
                    || mar.cyTopHeight < 0
                    || mar.cyBottomHeight < 0
                {
                    let zero = MARGINS {
                        cxLeftWidth: 0,
                        cxRightWidth: 0,
                        cyTopHeight: 0,
                        cyBottomHeight: 0,
                    };
                    let addr = ORIG_DWM_EXTEND_FRAME.load(Ordering::Acquire);
                    let orig: FnDwmExtendFrameIntoClientArea = std::mem::transmute(addr);
                    return orig(hwnd, &zero);
                }
            }
            let addr = ORIG_DWM_EXTEND_FRAME.load(Ordering::Acquire);
            let orig: FnDwmExtendFrameIntoClientArea = std::mem::transmute(addr);
            orig(hwnd, p_mar_inset)
        },
        || {
            let addr = ORIG_DWM_EXTEND_FRAME.load(Ordering::Acquire);
            let orig: FnDwmExtendFrameIntoClientArea = std::mem::transmute(addr);
            orig(hwnd, p_mar_inset)
        },
    )
}

unsafe extern "system" fn begin_paint_hook(hwnd: HWND, lp_paint: *mut PAINTSTRUCT) -> HDC {
    let orig: FnBeginPaint = std::mem::transmute(ORIG_BEGIN_PAINT.load(Ordering::Acquire));
    guard_hook(
        "BeginPaint",
        || {
            let hdc = orig(hwnd, lp_paint);
            if !hdc.is_invalid() && is_hwnd_under_active_glass(hwnd) {
                GLASS_PAINT_DEPTH.with(|d| d.set(d.get().saturating_add(1)));
            }
            hdc
        },
        || orig(hwnd, lp_paint),
    )
}

unsafe extern "system" fn end_paint_hook(hwnd: HWND, lp_paint: *const PAINTSTRUCT) -> BOOL {
    let orig: FnEndPaint = std::mem::transmute(ORIG_END_PAINT.load(Ordering::Acquire));
    guard_hook(
        "EndPaint",
        || {
            if is_hwnd_under_active_glass(hwnd) {
                GLASS_PAINT_DEPTH.with(|d| d.set(d.get().saturating_sub(1)));
            }
            orig(hwnd, lp_paint)
        },
        || orig(hwnd, lp_paint),
    )
}

pub unsafe fn install_explorer_glass_hooks() {
    if let Ok(hmod) = GetModuleHandleW(windows::core::w!("dwmapi.dll")) {
        if let Some(proc) = GetProcAddress(hmod, windows::core::s!("DwmExtendFrameIntoClientArea"))
        {
            if let Ok(orig) = MinHook::create_hook(
                proc as *mut c_void,
                dwm_extend_frame_hook as *mut c_void,
            ) {
                ORIG_DWM_EXTEND_FRAME.store(orig as usize, Ordering::Release);
            }
        }
    }
    if let Ok(user32) = GetModuleHandleW(windows::core::w!("user32.dll")) {
        if let Some(proc) = GetProcAddress(user32, windows::core::s!("BeginPaint")) {
            if let Ok(orig) =
                MinHook::create_hook(proc as *mut c_void, begin_paint_hook as *mut c_void)
            {
                ORIG_BEGIN_PAINT.store(orig as usize, Ordering::Release);
            }
        }
        if let Some(proc) = GetProcAddress(user32, windows::core::s!("EndPaint")) {
            if let Ok(orig) =
                MinHook::create_hook(proc as *mut c_void, end_paint_hook as *mut c_void)
            {
                ORIG_END_PAINT.store(orig as usize, Ordering::Release);
            }
        }
    }
}

fn refresh_from_shm_if_changed() -> bool {
    let Some(snap) = read_glass_shm_snapshot() else {
        if LAST_REVISION.load(Ordering::Acquire) == 0 {
            let cfg = load_glass_config();
            if cfg.mode == ExplorerBackdropMode::Glass {
                let os = detect_os_build();
                let mut payload = GlassLivePayload::default();
                payload.config = cfg;
                if let Ok(fp) = read_dwmapi_fingerprint() {
                    if let Some(cached) = load_cached_probe(&TagsStore::app_data_dir(), &os, &fp) {
                        payload.capability = cached.backend;
                    }
                }
                if let Ok(mut guard) = live_payload_lock().write() {
                    *guard = payload;
                }
                return true;
            }
        }
        return false;
    };
    let prev = LAST_REVISION.load(Ordering::Acquire);
    if snap.revision != prev {
        if !snap.payload.kill_switch && snap.payload.config.mode == ExplorerBackdropMode::Glass {
            // Allow tray --glass-on to recover from a prior manual kill switch on new revision
            reset_kill_switch();
        }
        if snap.payload.kill_switch {
            trigger_kill_switch("kill_switch flag set via IPC");
        }
        if let Ok(mut guard) = live_payload_lock().write() {
            *guard = snap.payload;
        }
        LAST_REVISION.store(snap.revision, Ordering::Release);
        return true;
    }
    false
}

pub fn start_glass_watcher_thread() {
    let _ = refresh_from_shm_if_changed();
    sync_all_explorer_windows(true);
    crate::taskbar_glass::sync_all_taskbar_windows(true);

    let mut last_tb_diag_seq = current_glass_payload().diag_seq;
    std::thread::spawn(move || loop {
        let signaled = wait_for_glass_update(33);
        unsafe {
            let ctrl = GetAsyncKeyState(VK_CONTROL.0 as i32) < 0;
            let alt = GetAsyncKeyState(VK_MENU.0 as i32) < 0;
            let shift = GetAsyncKeyState(VK_SHIFT.0 as i32) < 0;
            let g_key = GetAsyncKeyState('G' as i32) < 0;
            if ctrl && alt && shift && g_key && !is_glass_disabled() {
                trigger_kill_switch("Ctrl+Alt+Shift+G emergency hotkey");
                sync_all_explorer_windows(true);
                crate::taskbar_glass::sync_all_taskbar_windows(true);
            }
        }
        let changed = refresh_from_shm_if_changed() || signaled;
        crate::glass_diag::flush_if_expired();
        let cur_diag_seq = current_glass_payload().diag_seq;
        if cur_diag_seq != 0 && cur_diag_seq != last_tb_diag_seq {
            last_tb_diag_seq = cur_diag_seq;
            crate::taskbar_glass::sync_all_taskbar_windows(true);
            crate::taskbar_glass::flush_taskbar_diag_file();
        }
        if changed || is_glass_mode_active() {
            sync_all_explorer_windows(changed);
            crate::taskbar_glass::sync_all_taskbar_windows(changed);
        }
    });
}
