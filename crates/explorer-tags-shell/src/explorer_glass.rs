use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};

use explorer_glass_core::{
    disable_target_per_pixel_alpha, enable_target_per_pixel_alpha, CaptionButton,
    ExplorerBackdropMode, ExplorerGlassAreas, GlassConfig, GlassError, GlassGraphicsContext,
    GlassSurface,
};
use explorer_glass_dwm::{detect_os_build, load_cached_probe, read_dwmapi_fingerprint};
use explorer_tags_core::{
    detect_system_theme, load_glass_config, read_glass_shm_snapshot, wait_for_glass_update,
    GlassLivePayload, TagsStore,
};
use minhook::MinHook;
use windows::core::{HRESULT, PCWSTR};
use windows::Win32::Foundation::{BOOL, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_CLOAK};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromWindow, PatBlt, RedrawWindow, WindowFromDC, BLACKNESS, HDC,
    MONITORINFO, MONITOR_DEFAULTTONEAREST, PAINTSTRUCT, RDW_ALLCHILDREN, RDW_FRAME, RDW_INVALIDATE,
};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, ReleaseCapture, SetCapture, TrackMouseEvent, UnregisterHotKey, HOT_KEY_MODIFIERS,
    MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, TME_LEAVE, TME_NONCLIENT, TRACKMOUSEEVENT,
};
use windows::Win32::UI::Shell::{
    DefSubclassProc, FOLDERID_ControlPanelFolder, RemoveWindowSubclass, SHGetKnownFolderIDList,
    SHGetNameFromIDList, SetWindowSubclass, KF_FLAG_DEFAULT, SIGDN_NORMALDISPLAY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, CreateWindowExW, DefWindowProcW, DispatchMessageW, EnumChildWindows,
    EnumWindows, GetAncestor, GetClassNameW, GetClientRect, GetCursorPos, GetDesktopWindow,
    GetForegroundWindow, GetGUIThreadInfo, GetMessageW, GetSystemMenu, GetWindowLongPtrW, GetWindowRect,
    GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible, IsZoomed,
    KillTimer, LoadCursorW, PostMessageW, RegisterClassW, RegisterWindowMessageW,
    SendMessageTimeoutW, SendMessageW, SetCursor, SetTimer, SetWindowLongPtrW, SetWindowPos,
    SetWindowsHookExW, TrackPopupMenu, TranslateMessage, UnhookWindowsHookEx, CWPSTRUCT,
    EVENT_OBJECT_HIDE, EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_NAMECHANGE, EVENT_OBJECT_REORDER,
    EVENT_OBJECT_SHOW, EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_MINIMIZEEND, EVENT_SYSTEM_MOVESIZEEND,
    EVENT_SYSTEM_MOVESIZESTART, GA_PARENT, GA_ROOT,
    GUITHREADINFO, GUI_INMOVESIZE, GWL_STYLE, HHOOK, HMENU, HTCAPTION, HTTRANSPARENT, MINMAXINFO,
    MSG, SC_CLOSE, SC_MAXIMIZE,
    SC_MINIMIZE, SC_MOVE, SC_RESTORE, SHOW_WINDOW_CMD, SMTO_ABORTIFHUNG, SWP_FRAMECHANGED,
    SWP_HIDEWINDOW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, SW_HIDE,
    TPM_RETURNCMD, TPM_RIGHTBUTTON, WH_CALLWNDPROC, WINDOWPOS, WINDOW_EX_STYLE, WINDOW_STYLE,
    WINEVENT_OUTOFCONTEXT, WM_ACTIVATE, WM_CAPTURECHANGED, WM_DESTROY, WM_DISPLAYCHANGE,
    WM_DPICHANGED, WM_DWMCOMPOSITIONCHANGED, WM_ENTERSIZEMOVE, WM_ERASEBKGND, WM_EXITSIZEMOVE,
    WM_CLOSE, WM_GETMINMAXINFO, WM_HOTKEY, WM_HSCROLL, WM_LBUTTONUP, WM_MOUSEWHEEL, WM_MOUSEMOVE, WM_MOVE,
    WM_NCACTIVATE, WM_NCDESTROY, WM_NCHITTEST, WM_NCLBUTTONDBLCLK, WM_NCLBUTTONDOWN,
    WM_NCLBUTTONUP, WM_NCMOUSELEAVE, WM_NCMOUSEMOVE, WM_NCPAINT, WM_NCRBUTTONDBLCLK,
    WM_NCRBUTTONDOWN, WM_NCRBUTTONUP, WM_PARENTNOTIFY, WM_SETCURSOR, WM_SETTINGCHANGE, WM_SETTEXT,
    WM_SHOWWINDOW, WM_SIZE, WM_SYSCOMMAND, WM_THEMECHANGED, WM_TIMER, WM_VSCROLL,
    WM_WINDOWPOSCHANGED, WM_WINDOWPOSCHANGING, WNDCLASSW, WS_BORDER, WS_CAPTION, WS_THICKFRAME,
    WS_VISIBLE,
};

use crate::safety::{guard_hook, is_glass_disabled, reset_kill_switch, trigger_kill_switch};
use crate::titlebar_glass::CaptionOverlayChild;

const SUBCLASS_ID: usize = 0x4547_4C53; // "EGLS"
const CHILD_SUBCLASS_ID: usize = 0x4547_4348; // "EGCH"
const IDLE_TRIM_TIMER_ID: usize = 0x4547_4954; // "EGIT"
const UNCLOAK_FAILSAFE_TIMER_ID: usize = 0x4547_5543; // "EGUC"
const UWP_FOLLOW_TIMER_ID: usize = 0x4547_5550; // "EGUP"
const DRAG_FOLLOW_TIMER_ID: usize = 0x4547_4447; // "EGDG"
const EVENT_OBJECT_CLOAKED_ID: u32 = 0x8017;
const EVENT_OBJECT_UNCLOAKED_ID: u32 = 0x8018;
const KILLSWITCH_HOTKEY_ID: i32 = 0x4547;

const CHILD_ROLE_RIBBON: usize = 1 << 0;
const CHILD_ROLE_TREEVIEW: usize = 1 << 1;
const CHILD_ROLE_GLASS_ERASE: usize = 1 << 2;

const AREA_TITLEBAR: u8 = 1 << 0;
const AREA_ADDRESS_BAR: u8 = 1 << 1;
const AREA_TOOLBAR: u8 = 1 << 2;
const AREA_NAV_PANE: u8 = 1 << 3;
const AREA_ITEMS_VIEW: u8 = 1 << 4;
const AREA_SCROLLBARS: u8 = 1 << 5;
const AREA_STATUS_BAR: u8 = 1 << 6;
const AREA_ALL_MASK: u8 = 0x7F;

type FnDwmExtendFrameIntoClientArea =
    unsafe extern "system" fn(HWND, *const MARGINS) -> HRESULT;
type FnBeginPaint = unsafe extern "system" fn(HWND, *mut PAINTSTRUCT) -> HDC;
type FnEndPaint = unsafe extern "system" fn(HWND, *const PAINTSTRUCT) -> BOOL;
type FnShowWindow = unsafe extern "system" fn(HWND, SHOW_WINDOW_CMD) -> BOOL;
type FnCreateWindowExW = unsafe extern "system" fn(
    WINDOW_EX_STYLE,
    PCWSTR,
    PCWSTR,
    WINDOW_STYLE,
    i32,
    i32,
    i32,
    i32,
    HWND,
    HMENU,
    windows::Win32::Foundation::HINSTANCE,
    *const c_void,
) -> HWND;

static ORIG_DWM_EXTEND_FRAME: AtomicUsize = AtomicUsize::new(0);
static ORIG_BEGIN_PAINT: AtomicUsize = AtomicUsize::new(0);
static ORIG_END_PAINT: AtomicUsize = AtomicUsize::new(0);
static ORIG_SHOW_WINDOW: AtomicUsize = AtomicUsize::new(0);
static ORIG_CREATE_WINDOW_EX_W: AtomicUsize = AtomicUsize::new(0);
static GLASS_ACTIVE_FAST: AtomicBool = AtomicBool::new(false);
static GLASS_AREAS_BITS: AtomicU8 = AtomicU8::new(AREA_ALL_MASK);
static CACHED_IS_DARK: AtomicBool = AtomicBool::new(true);
static LOCALIZED_CPL_NAME: OnceLock<Vec<u16>> = OnceLock::new();
static LIVE_PAYLOAD: OnceLock<RwLock<GlassLivePayload>> = OnceLock::new();
static ACTIVE_GLASS_HWNDS: OnceLock<Mutex<HashSet<isize>>> = OnceLock::new();
static EXCLUDED_HWNDS: OnceLock<Mutex<HashSet<isize>>> = OnceLock::new();
static CLOSING_HWNDS: OnceLock<Mutex<HashSet<isize>>> = OnceLock::new();
static SUBCLASSED_HWNDS: OnceLock<Mutex<HashSet<isize>>> = OnceLock::new();
static SHARED_GFX_CTX: OnceLock<Mutex<Option<Arc<GlassGraphicsContext>>>> = OnceLock::new();
static SYNC_MSG_ID: OnceLock<u32> = OnceLock::new();
static ZSYNC_MSG_ID: OnceLock<u32> = OnceLock::new();
static UWP_SYNC_MSG_ID: OnceLock<u32> = OnceLock::new();
static IDLE_TRIM_MSG_ID: OnceLock<u32> = OnceLock::new();
static UWP_SYNC_PENDING: AtomicBool = AtomicBool::new(false);
static EVENT_HOST_HWND: AtomicUsize = AtomicUsize::new(0);
static LAST_REVISION: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy)]
struct LiveResizeState {
    hwnd_raw: isize,
    hit_test: u32,
    start_pt: POINT,
    start_rc: RECT,
}

thread_local! {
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
    static IN_OPEN_HOOK: Cell<bool> = const { Cell::new(false) };
}

struct OpenHookGuard;

impl OpenHookGuard {
    fn try_enter() -> Option<Self> {
        IN_OPEN_HOOK.with(|f| {
            if f.get() {
                None
            } else {
                f.set(true);
                Some(Self)
            }
        })
    }
}

impl Drop for OpenHookGuard {
    fn drop(&mut self) {
        IN_OPEN_HOOK.with(|f| f.set(false));
    }
}

struct CloakGuard {
    hwnd: HWND,
    active: bool,
}

impl CloakGuard {
    unsafe fn enter(hwnd: HWND) -> Self {
        set_window_cloak(hwnd, true);
        let _ = SetTimer(hwnd, UNCLOAK_FAILSAFE_TIMER_ID, 150, None);
        Self { hwnd, active: true }
    }
}

impl Drop for CloakGuard {
    fn drop(&mut self) {
        if self.active && !self.hwnd.0.is_null() {
            // SAFETY: Always uncloak and cancel fail-safe timer on scope exit so Explorer can never stay invisible.
            unsafe {
                let _ = KillTimer(self.hwnd, UNCLOAK_FAILSAFE_TIMER_ID);
                set_window_cloak(self.hwnd, false);
            }
            self.active = false;
        }
    }
}

unsafe fn set_window_cloak(hwnd: HWND, cloak: bool) {
    if hwnd.0.is_null() {
        return;
    }
    let val: BOOL = BOOL(if cloak { 1 } else { 0 });
    let _ = DwmSetWindowAttribute(
        hwnd,
        DWMWA_CLOAK,
        &val as *const BOOL as *const c_void,
        std::mem::size_of::<BOOL>() as u32,
    );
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

fn closing_hwnds_lock() -> &'static Mutex<HashSet<isize>> {
    CLOSING_HWNDS.get_or_init(|| Mutex::new(HashSet::new()))
}

fn sync_msg_id() -> u32 {
    *SYNC_MSG_ID.get_or_init(|| {
        // SAFETY: Registering a process-wide custom Win32 window message identifier.
        unsafe { RegisterWindowMessageW(windows::core::w!("ExplorerTagsGlassSyncMsg")) }
    })
}

fn zsync_msg_id() -> u32 {
    *ZSYNC_MSG_ID.get_or_init(|| {
        // SAFETY: Registering a process-wide custom Win32 window message identifier.
        unsafe { RegisterWindowMessageW(windows::core::w!("ExplorerTagsGlassZSyncMsg")) }
    })
}

fn shared_gfx_lock() -> &'static Mutex<Option<Arc<GlassGraphicsContext>>> {
    SHARED_GFX_CTX.get_or_init(|| Mutex::new(None))
}

pub fn shared_glass_ctx() -> Option<Arc<GlassGraphicsContext>> {
    let mut guard = shared_gfx_lock().lock().ok()?;
    if let Some(ctx) = guard.as_ref() {
        return Some(Arc::clone(ctx));
    }
    let ctx = Arc::new(GlassGraphicsContext::new().ok()?);
    *guard = Some(Arc::clone(&ctx));
    Some(ctx)
}

pub fn existing_shared_glass_ctx() -> Option<Arc<GlassGraphicsContext>> {
    shared_gfx_lock()
        .lock()
        .ok()
        .and_then(|g| g.as_ref().cloned())
}

pub fn trim_shared_glass_ctx() {
    if let Some(ctx) = existing_shared_glass_ctx() {
        ctx.trim();
    }
}

pub fn reset_shared_glass_ctx() {
    let dropped = shared_gfx_lock().lock().ok().and_then(|mut g| g.take());
    drop(dropped);
}

pub fn handle_glass_error(err: &GlassError) -> bool {
    if matches!(err, GlassError::DeviceLost) {
        reset_shared_glass_ctx();
        true
    } else {
        false
    }
}

pub fn active_explorer_surface_count() -> usize {
    active_hwnds_lock()
        .lock()
        .map(|s| s.len())
        .unwrap_or(0)
}

pub fn has_active_explorer_glass() -> bool {
    active_explorer_surface_count() > 0
}

pub fn should_refresh_wallpaper_on_settingchange(wparam: usize, _lparam: isize) -> bool {
    const SPI_SETDESKWALLPAPER: usize = 0x0014;
    wparam == SPI_SETDESKWALLPAPER
}

pub(crate) fn is_immersive_color_set_settingchange(wparam: usize, lparam: isize) -> bool {
    // Windows only passes a NUL-terminated UTF-16 section string in `lParam` when `wParam == 0`.
    // For SPI_* notifications (`wParam != 0`), `lParam` can be a non-string pointer (e.g. `RECT*`)
    // or integer flag; dereferencing it would risk an access violation inside `explorer.exe`.
    if wparam != 0 || lparam == 0 {
        return false;
    }
    // SAFETY: For `WM_SETTINGCHANGE` with `wParam == 0`, non-null `lParam` is a NUL-terminated UTF-16 string pointer.
    unsafe {
        let ptr = lparam as *const u16;
        let mut len = 0usize;
        while len < 64 && *ptr.add(len) != 0 {
            len += 1;
        }
        let slice = std::slice::from_raw_parts(ptr, len);
        utf16_contains_ascii_icase(slice, "immersivecolorset")
    }
}

fn idle_trim_msg_id() -> u32 {
    *IDLE_TRIM_MSG_ID.get_or_init(|| {
        // SAFETY: Registering a process-wide custom Win32 window message identifier.
        unsafe { RegisterWindowMessageW(windows::core::w!("ExplorerTagsGlassIdleTrimMsg")) }
    })
}

pub fn schedule_idle_trim() {
    let raw = EVENT_HOST_HWND.load(Ordering::Acquire);
    if raw == 0 {
        return;
    }
    let hwnd = HWND(raw as *mut c_void);
    // SAFETY: Posting async idle-trim schedule message to `ExplorerTagsGlassEventHost`.
    unsafe {
        let _ = PostMessageW(hwnd, idle_trim_msg_id(), WPARAM(0), LPARAM(0));
    }
}

fn release_all_thread_gdi_scratch() {
    crate::gdi_alpha::release_thread_scratch();
    crate::panel_glass::release_thread_scratch();
    crate::scrollbar_glass::release_thread_scratch();
    crate::titlebar_glass::release_thread_scratch();
    crate::visual_hooks::release_thread_scratch();
}

unsafe fn prune_dead_hwnds() {
    for lock in [
        active_hwnds_lock(),
        excluded_hwnds_lock(),
        closing_hwnds_lock(),
        subclassed_hwnds_lock(),
    ] {
        if let Ok(mut set) = lock.lock() {
            set.retain(|&raw| IsWindow(HWND(raw as *mut c_void)).as_bool());
        }
    }
}

fn uwp_sync_msg_id() -> u32 {
    *UWP_SYNC_MSG_ID.get_or_init(|| {
        // SAFETY: Registering a process-wide custom Win32 window message identifier.
        unsafe { RegisterWindowMessageW(windows::core::w!("ExplorerTagsGlassUwpSyncMsg")) }
    })
}

pub fn post_uwp_backdrop_sync() {
    let raw = EVENT_HOST_HWND.load(Ordering::Acquire);
    if raw == 0 {
        return;
    }
    let hwnd = HWND(raw as *mut c_void);
    // SAFETY: Posting async sync notification to the dedicated `ExplorerTagsGlassEventHost` window.
    unsafe {
        if !UWP_SYNC_PENDING.swap(true, Ordering::AcqRel)
            && PostMessageW(hwnd, uwp_sync_msg_id(), WPARAM(0), LPARAM(0)).is_err()
        {
            UWP_SYNC_PENDING.store(false, Ordering::Release);
        }
    }
}

unsafe fn sync_uwp_and_update_timer(host: HWND, opening: bool) {
    thread_local! {
        static INTERVAL: Cell<u32> = const { Cell::new(0) };
    }
    let Some(interval) = crate::uwp_shell_glass::sync_on_event_thread(opening) else { return };
    if host.0.is_null() {
        return;
    }
    // Resetting an existing timer on every move can starve WM_TIMER indefinitely.
    INTERVAL.with(|current| {
        if current.get() != interval {
            if interval == 0 {
                let _ = KillTimer(host, UWP_FOLLOW_TIMER_ID);
                current.set(0);
            } else if SetTimer(host, UWP_FOLLOW_TIMER_ID, interval, None) != 0 {
                current.set(interval);
            }
        }
    });
}

fn pack_areas(a: ExplorerGlassAreas) -> u8 {
    let mut b = 0u8;
    if a.titlebar { b |= AREA_TITLEBAR; }
    if a.address_bar { b |= AREA_ADDRESS_BAR; }
    if a.toolbar { b |= AREA_TOOLBAR; }
    if a.nav_pane { b |= AREA_NAV_PANE; }
    if a.items_view { b |= AREA_ITEMS_VIEW; }
    if a.scrollbars { b |= AREA_SCROLLBARS; }
    if a.status_bar { b |= AREA_STATUS_BAR; }
    b
}

fn unpack_areas(b: u8) -> ExplorerGlassAreas {
    ExplorerGlassAreas {
        titlebar: (b & AREA_TITLEBAR) != 0,
        address_bar: (b & AREA_ADDRESS_BAR) != 0,
        toolbar: (b & AREA_TOOLBAR) != 0,
        nav_pane: (b & AREA_NAV_PANE) != 0,
        items_view: (b & AREA_ITEMS_VIEW) != 0,
        scrollbars: (b & AREA_SCROLLBARS) != 0,
        status_bar: (b & AREA_STATUS_BAR) != 0,
    }
}

fn update_fast_caches(payload: &GlassLivePayload) {
    let active = !payload.kill_switch && payload.config.mode == ExplorerBackdropMode::Glass;
    GLASS_ACTIVE_FAST.store(active, Ordering::Release);
    GLASS_AREAS_BITS.store(pack_areas(payload.config.explorer_areas), Ordering::Release);
    CACHED_IS_DARK.store(detect_system_theme("auto").is_dark, Ordering::Release);
}

pub fn cached_is_dark() -> bool {
    CACHED_IS_DARK.load(Ordering::Relaxed)
}

pub fn refresh_cached_theme() {
    CACHED_IS_DARK.store(detect_system_theme("auto").is_dark, Ordering::Release);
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
    unpack_areas(GLASS_AREAS_BITS.load(Ordering::Relaxed))
}

pub fn is_glass_mode_active() -> bool {
    !is_glass_disabled() && GLASS_ACTIVE_FAST.load(Ordering::Relaxed)
}

pub fn is_hwnd_under_active_glass(hwnd: HWND) -> bool {
    if !is_glass_mode_active() || hwnd.0.is_null() {
        return false;
    }
    // SAFETY: Resolving top-level ancestor HWND for membership check.
    let root = unsafe { GetAncestor(hwnd, GA_ROOT) };
    let target = if root.0.is_null() { hwnd } else { root };
    active_hwnds_lock()
        .lock()
        .map(|set| set.contains(&(target.0 as isize)))
        .unwrap_or(false)
}

pub fn is_current_thread_under_active_glass() -> bool {
    // Only trust active BeginPaint/EndPaint depth so `#32770` Properties dialogs and Control Panel
    // windows sharing a thread with an open glass Explorer window are never modified.
    is_glass_mode_active() && GLASS_PAINT_DEPTH.with(|d| d.get() > 0)
}

pub fn is_dc_under_active_glass(hdc: HDC) -> bool {
    if !is_glass_mode_active() || hdc.is_invalid() {
        return false;
    }
    // SAFETY: Resolving HWND owning `hdc` if any.
    let hwnd = unsafe { WindowFromDC(hdc) };
    if !hwnd.0.is_null() {
        is_hwnd_under_active_glass(hwnd)
    } else {
        is_current_thread_under_active_glass()
    }
}

#[inline]
fn utf16_eq_ascii(slice: &[u16], ascii: &str) -> bool {
    let bytes = ascii.as_bytes();
    slice.len() == bytes.len()
        && slice
            .iter()
            .zip(bytes.iter())
            .all(|(&w, &b)| w == b as u16)
}

#[inline]
fn utf16_contains_slice(haystack: &[u16], needle: &[u16]) -> bool {
    if needle.is_empty() || needle.len() > haystack.len() {
        return false;
    }
    haystack.windows(needle.len()).any(|win| win == needle)
}

fn utf16_contains_ascii_icase(haystack: &[u16], ascii_lower: &str) -> bool {
    let nb = ascii_lower.as_bytes();
    if nb.is_empty() || nb.len() > haystack.len() {
        return false;
    }
    haystack.windows(nb.len()).any(|win| {
        win.iter().zip(nb.iter()).all(|(&w, &b)| {
            let lo = if w >= b'A' as u16 && w <= b'Z' as u16 {
                w + 32
            } else {
                w
            };
            lo == b as u16
        })
    })
}

fn localized_control_panel_name() -> &'static [u16] {
    LOCALIZED_CPL_NAME
        .get_or_init(|| {
            // SAFETY: Resolving localized display name of `FOLDERID_ControlPanelFolder` once via Shell COM APIs.
            unsafe {
                if let Ok(pidl) =
                    SHGetKnownFolderIDList(&FOLDERID_ControlPanelFolder, KF_FLAG_DEFAULT.0 as u32, None)
                {
                    if !pidl.is_null() {
                        let name_res = SHGetNameFromIDList(pidl, SIGDN_NORMALDISPLAY);
                        CoTaskMemFree(Some(pidl as *const c_void));
                        if let Ok(pwstr) = name_res {
                            let s = pwstr.to_string().unwrap_or_default();
                            CoTaskMemFree(Some(pwstr.0 as *const c_void));
                            let trimmed = s.trim();
                            if !trimmed.is_empty() {
                                return trimmed.encode_utf16().collect();
                            }
                        }
                    }
                }
            }
            Vec::new()
        })
        .as_slice()
}

fn text_matches_control_panel(utf16: &[u16]) -> bool {
    if utf16.is_empty() {
        return false;
    }
    let cpl_loc = localized_control_panel_name();
    if !cpl_loc.is_empty() && utf16_contains_slice(utf16, cpl_loc) {
        return true;
    }
    if utf16_contains_ascii_icase(utf16, "control panel")
        || utf16_contains_ascii_icase(utf16, "::{26ee0668-")
        || utf16_contains_ascii_icase(utf16, "::{bb06c0e4-")
    {
        return true;
    }
    // Literal Russian fallback: "Панель управления"
    const RU_CPL: [u16; 17] = [
        0x041F, 0x0430, 0x043D, 0x0435, 0x043B, 0x044C, 0x0020, 0x0443, 0x043F, 0x0440, 0x0430,
        0x0432, 0x043B, 0x0435, 0x043D, 0x0438, 0x044F,
    ];
    utf16_contains_slice(utf16, &RU_CPL)
}

unsafe fn is_explorer_top_window_stack(hwnd: HWND) -> bool {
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
    let mut cls = [0u16; 64];
    let len = GetClassNameW(hwnd, &mut cls);
    if len <= 0 {
        return false;
    }
    let slice = &cls[..len as usize];
    utf16_eq_ascii(slice, "CabinetWClass") || utf16_eq_ascii(slice, "ExploreWClass")
}

unsafe fn is_explorer_top_window(hwnd: HWND) -> bool {
    is_explorer_top_window_stack(hwnd)
}

struct CplScanState {
    explicit_cpl: bool,
    has_direct_ui: bool,
    has_def_view: bool,
    has_shell_tab: bool,
    address_is_cpl: bool,
}

unsafe extern "system" fn check_excluded_child_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let state = &mut *(lparam.0 as *mut CplScanState);
    let mut cls = [0u16; 64];
    let len = GetClassNameW(hwnd, &mut cls);
    if len <= 0 {
        return BOOL(1);
    }
    let slice = &cls[..len as usize];
    if utf16_eq_ascii(slice, "Control Panel") || utf16_eq_ascii(slice, "CControlPanelView") {
        state.explicit_cpl = true;
        return BOOL(0);
    }
    if utf16_eq_ascii(slice, "SHELLDLL_DefView") {
        state.has_def_view = true;
    } else if utf16_eq_ascii(slice, "DirectUIHWND") {
        state.has_direct_ui = true;
    } else if utf16_eq_ascii(slice, "ShellTabWindowClass") {
        state.has_shell_tab = true;
    } else if utf16_eq_ascii(slice, "ToolbarWindow32") || utf16_eq_ascii(slice, "Edit") {
        let mut txt = [0u16; 256];
        let tlen = GetWindowTextW(hwnd, &mut txt);
        if tlen > 0 && text_matches_control_panel(&txt[..tlen as usize]) {
            state.address_is_cpl = true;
            return BOOL(0);
        }
    }
    BOOL(1)
}

unsafe fn should_exclude_explorer_hwnd(hwnd: HWND) -> bool {
    let mut cls = [0u16; 64];
    let len = GetClassNameW(hwnd, &mut cls);
    if len > 0 && utf16_eq_ascii(&cls[..len as usize], "#32770") {
        return true;
    }

    let mut title = [0u16; 256];
    let tlen = GetWindowTextW(hwnd, &mut title);
    let has_non_empty_title = tlen > 0;
    if has_non_empty_title && text_matches_control_panel(&title[..tlen as usize]) {
        return true;
    }

    let mut scan = CplScanState {
        explicit_cpl: false,
        has_direct_ui: false,
        has_def_view: false,
        has_shell_tab: false,
        address_is_cpl: false,
    };
    let _ = EnumChildWindows(
        hwnd,
        Some(check_excluded_child_proc),
        LPARAM(&mut scan as *mut CplScanState as isize),
    );
    if scan.explicit_cpl || scan.address_is_cpl {
        return true;
    }
    // Classic Win10 Control Panel applet pages (e.g. "Система" / System Properties) host
    // ShellTabWindowClass + DirectUIHWND inside CabinetWClass WITHOUT SHELLDLL_DefView.
    // Guard with `!already_active && is_visible && has_non_empty_title` so closing folders
    // (whose SHELLDLL_DefView tears down before CabinetWClass) or hidden/new windows are never misclassified.
    let already_active = active_hwnds_lock()
        .lock()
        .map(|s| s.contains(&(hwnd.0 as isize)))
        .unwrap_or(false);
    let is_visible = IsWindowVisible(hwnd).as_bool();
    !already_active
        && is_visible
        && has_non_empty_title
        && scan.has_shell_tab
        && scan.has_direct_ui
        && !scan.has_def_view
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
    let is_dark = cached_is_dark();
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

fn classify_child_role_bits(slice: &[u16]) -> usize {
    let is_ribbon = utf16_eq_ascii(slice, "UIRibbonWorkPane")
        || utf16_eq_ascii(slice, "UIRibbonCommandBarDock")
        || utf16_eq_ascii(slice, "UIRibbonCommandBar")
        || utf16_eq_ascii(slice, "NUIPane")
        || utf16_eq_ascii(slice, "NetUIHWND");
    if is_ribbon {
        return CHILD_ROLE_RIBBON | CHILD_ROLE_GLASS_ERASE;
    }
    if utf16_eq_ascii(slice, "SysTreeView32") {
        return CHILD_ROLE_TREEVIEW;
    }
    let is_glass_erase = utf16_eq_ascii(slice, "WorkerW")
        || utf16_eq_ascii(slice, "ReBarWindow32")
        || utf16_eq_ascii(slice, "TravelBand")
        || utf16_eq_ascii(slice, "UpBand")
        || utf16_eq_ascii(slice, "Address Band Root")
        || utf16_eq_ascii(slice, "Breadcrumb Parent")
        || utf16_eq_ascii(slice, "UniversalSearchBand")
        || utf16_eq_ascii(slice, "Search Box")
        || utf16_eq_ascii(slice, "SearchEditBoxWrapperClass")
        || utf16_eq_ascii(slice, "ToolbarWindow32")
        || utf16_eq_ascii(slice, "Edit")
        || utf16_eq_ascii(slice, "SysHeader32");
    if is_glass_erase {
        CHILD_ROLE_GLASS_ERASE
    } else {
        0
    }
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
            let role_bits = ref_data & 0x7;
            let root_key = (ref_data & !0x7) as isize;
            if umsg == WM_NCDESTROY {
                let key = hwnd.0 as isize;
                THREAD_CHILD_SUBCLASSES.with(|m| {
                    if let Ok(mut map) = m.try_borrow_mut() {
                        if let Some(set) = map.get_mut(&root_key) {
                            set.remove(&key);
                        }
                    }
                });
                let _ = RemoveWindowSubclass(hwnd, Some(child_glass_subclass_proc), CHILD_SUBCLASS_ID);
                return DefSubclassProc(hwnd, umsg, wparam, lparam);
            }

            if is_hwnd_under_active_glass(hwnd) {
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
                            || (role_bits & CHILD_ROLE_RIBBON) != 0
                        {
                            return LRESULT(HTTRANSPARENT as isize);
                        }
                    }
                }
                if umsg == WM_ERASEBKGND && wparam.0 != 0 {
                    if (role_bits & CHILD_ROLE_TREEVIEW) != 0 {
                        return LRESULT(1);
                    }
                    if (role_bits & CHILD_ROLE_GLASS_ERASE) != 0 {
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
                if (role_bits & CHILD_ROLE_TREEVIEW) != 0
                    && current_glass_areas().scrollbars
                    && matches!(
                        umsg,
                        WM_NCPAINT | WM_VSCROLL | WM_HSCROLL | WM_MOUSEWHEEL | WM_NCMOUSEMOVE | WM_NCMOUSELEAVE
                    )
                {
                    let dpi = match GetDpiForWindow(hwnd) {
                        0 => 96,
                        d => d,
                    };
                    let is_dark = cached_is_dark();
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
    if !already {
        let mut cls = [0u16; 64];
        let len = GetClassNameW(hwnd, &mut cls);
        let role_bits = if len > 0 {
            classify_child_role_bits(&cls[..len as usize])
        } else {
            0
        };
        // Encode role bits into the low 3 bits of dwRefData (HWNDs are >= 8-byte aligned on Win64).
        let packed_ref = ((root_key as usize) & !0x7) | (role_bits & 0x7);
        if SetWindowSubclass(
            hwnd,
            Some(child_glass_subclass_proc),
            CHILD_SUBCLASS_ID,
            packed_ref,
        )
        .as_bool()
        {
            THREAD_CHILD_SUBCLASSES.with(|m| {
                if let Ok(mut map) = m.try_borrow_mut() {
                    map.entry(root_key).or_default().insert(key);
                }
            });
        }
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
    if closing_hwnds_lock()
        .lock()
        .map(|s| s.contains(&key))
        .unwrap_or(false)
    {
        return;
    }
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
            if let Some(ctx) = existing_shared_glass_ctx() {
                surf.detach(&ctx);
            }
            // Drop without marking destroyed so `GlassSurface::drop` still restores per-pixel alpha
            // on this live window even if the shared context was already reset.
            drop(surf);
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
            let thread_empty = THREAD_SURFACES
                .with(|m| m.try_borrow().map(|map| map.is_empty()).unwrap_or(false));
            if thread_empty {
                release_all_thread_gdi_scratch();
                schedule_idle_trim();
            }
        }
        return;
    }

    let payload = current_glass_payload();
    crate::gdi_alpha::ensure_lazy_iat_hooks_installed();
    if payload.diag_seq > 0 {
        crate::glass_diag::trigger_diag_capture(payload.diag_seq, hwnd);
    }
    let is_dark = cached_is_dark();
    let style = payload.config.surface_style_for_theme(is_dark);

    let exists = THREAD_SURFACES
        .with(|map_cell| map_cell.try_borrow().map(|m| m.contains_key(&key)).unwrap_or(false));
    if !exists && (!IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool()) {
        return;
    }

    apply_borderless_glass_style(hwnd);

    let Some(ctx_arc) = shared_glass_ctx() else {
        return;
    };
    let ctx: &GlassGraphicsContext = &ctx_arc;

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
            let mut device_lost = false;
            THREAD_SURFACES.with(|map_cell| {
                if let Ok(mut map) = map_cell.try_borrow_mut() {
                    if let Some(surf) = map.get_mut(&key) {
                        if let Err(e) = surf.apply_style(ctx, &style, Some(150)) {
                            device_lost |= handle_glass_error(&e);
                        }
                        if !device_lost {
                            if let Err(e) = surf.sync_window_geometry_opts(ctx, hwnd, true, false) {
                                device_lost |= handle_glass_error(&e);
                            }
                        }
                    }
                    if device_lost {
                        map.remove(&key);
                    }
                }
            });
            if device_lost {
                let _ = THREAD_APPLIED_STATE
                    .with(|st| st.try_borrow_mut().ok().and_then(|mut m| m.remove(&key)));
                let _ = PostMessageW(hwnd, sync_msg_id(), WPARAM(0), LPARAM(0));
                return;
            }
            THREAD_APPLIED_STATE.with(|st| {
                if let Ok(mut m) = st.try_borrow_mut() {
                    m.insert(key, (payload.revision, is_dark));
                }
            });
        }
        sync_caption_overlay_for_hwnd(hwnd);
        attach_child_subclasses(hwnd);
    } else {
        match GlassSurface::attach(ctx, hwnd, &payload.capability, &style) {
            Ok(surf) => {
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
                let _ = RedrawWindow(hwnd, None, None, RDW_FRAME | RDW_INVALIDATE | RDW_ALLCHILDREN);
            }
            Err(e) => {
                let _ = handle_glass_error(&e);
            }
        }
    }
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
    let Some(ctx_arc) = existing_shared_glass_ctx() else {
        return;
    };
    THREAD_SURFACES.with(|map_cell| {
        let Ok(mut map) = map_cell.try_borrow_mut() else {
            return;
        };
        if let Some(surf) = map.get_mut(&key) {
            f(&ctx_arc, surf);
        }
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
            if umsg == zsync_msg_id() {
                with_surface_mut(key, |ctx, surf| {
                    let _ = surf.ensure_z_order(ctx);
                });
                return LRESULT(0);
            }

            if umsg == WM_SETTEXT {
                let res = DefSubclassProc(hwnd, umsg, wparam, lparam);
                // Re-evaluate Control Panel / Properties exclusion dynamically on folder navigation.
                sync_surface_on_ui_thread(hwnd);
                return res;
            }
            if umsg == WM_PARENTNOTIFY && is_hwnd_under_active_glass(hwnd) {
                let ev = (wparam.0 & 0xFFFF) as u32;
                if ev == 1 /* WM_CREATE */ {
                    attach_child_subclasses(hwnd);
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
            } else if umsg == WM_TIMER && wparam.0 == UNCLOAK_FAILSAFE_TIMER_ID {
                let _ = KillTimer(hwnd, UNCLOAK_FAILSAFE_TIMER_ID);
                set_window_cloak(hwnd, false);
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
            } else if umsg == WM_SETTINGCHANGE {
                let wp_changed = should_refresh_wallpaper_on_settingchange(wparam.0, lparam.0);
                let theme_changed = is_immersive_color_set_settingchange(wparam.0, lparam.0);
                if wp_changed {
                    with_surface_mut(key, |ctx, surf| {
                        let _ = surf.refresh_wallpaper(ctx);
                    });
                }
                if theme_changed {
                    refresh_cached_theme();
                    THREAD_APPLIED_STATE.with(|st| {
                        if let Ok(mut m) = st.try_borrow_mut() {
                            m.remove(&key);
                        }
                    });
                    sync_surface_on_ui_thread(hwnd);
                }
            } else if umsg == WM_THEMECHANGED || umsg == WM_DWMCOMPOSITIONCHANGED {
                refresh_cached_theme();
                THREAD_APPLIED_STATE.with(|st| {
                    if let Ok(mut m) = st.try_borrow_mut() {
                        m.remove(&key);
                    }
                });
                sync_surface_on_ui_thread(hwnd);
            } else if umsg == WM_CLOSE {
                if let Ok(mut set) = closing_hwnds_lock().lock() {
                    set.insert(key);
                }
            } else if umsg == WM_DESTROY {
                if let Ok(mut set) = closing_hwnds_lock().lock() {
                    set.insert(key);
                }
                let _ = KillTimer(hwnd, UNCLOAK_FAILSAFE_TIMER_ID);
                set_window_cloak(hwnd, false);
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
                let _ = KillTimer(hwnd, UNCLOAK_FAILSAFE_TIMER_ID);
                set_window_cloak(hwnd, false);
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
                    if let Some(ctx) = existing_shared_glass_ctx() {
                        surf.detach_on_destroy(&ctx);
                    } else {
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
                if let Ok(mut set) = closing_hwnds_lock().lock() {
                    set.remove(&key);
                }
                if let Ok(mut set) = excluded_hwnds_lock().lock() {
                    set.remove(&key);
                }
                if let Ok(mut set) = active_hwnds_lock().lock() {
                    set.remove(&key);
                }
                if let Ok(mut set) = subclassed_hwnds_lock().lock() {
                    set.remove(&key);
                }
                let thread_empty = THREAD_SURFACES
                    .with(|m| m.try_borrow().map(|map| map.is_empty()).unwrap_or(false));
                if thread_empty {
                    release_all_thread_gdi_scratch();
                    schedule_idle_trim();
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
    if closing_hwnds_lock()
        .lock()
        .map(|s| s.contains(&key))
        .unwrap_or(false)
    {
        return;
    }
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

unsafe fn subclass_explorer_window_on_thread(hwnd: HWND) {
    let key = hwnd.0 as isize;
    let already = subclassed_hwnds_lock()
        .lock()
        .map(|s| s.contains(&key))
        .unwrap_or(false);
    if !already
        && SetWindowSubclass(hwnd, Some(explorer_glass_subclass_proc), SUBCLASS_ID, 0).as_bool()
    {
        if let Ok(mut set) = subclassed_hwnds_lock().lock() {
            set.insert(key);
        }
    }
}

unsafe extern "system" fn create_window_ex_w_hook(
    dw_ex_style: WINDOW_EX_STYLE,
    lp_class_name: PCWSTR,
    lp_window_name: PCWSTR,
    dw_style: WINDOW_STYLE,
    x: i32,
    y: i32,
    n_width: i32,
    n_height: i32,
    hwnd_parent: HWND,
    hmenu: HMENU,
    hinstance: windows::Win32::Foundation::HINSTANCE,
    lp_param: *const c_void,
) -> HWND {
    let orig: FnCreateWindowExW =
        std::mem::transmute(ORIG_CREATE_WINDOW_EX_W.load(Ordering::Acquire));
    guard_hook(
        "CreateWindowExW",
        || {
            let hwnd = orig(
                dw_ex_style,
                lp_class_name,
                lp_window_name,
                dw_style,
                x,
                y,
                n_width,
                n_height,
                hwnd_parent,
                hmenu,
                hinstance,
                lp_param,
            );
            if !hwnd.0.is_null() && is_glass_mode_active() {
                if let Some(_g) = OpenHookGuard::try_enter() {
                    if is_explorer_top_window_stack(hwnd) && !should_exclude_explorer_hwnd(hwnd) {
                        subclass_explorer_window_on_thread(hwnd);
                        if (dw_style & WS_VISIBLE).0 != 0 {
                            let _cloak = CloakGuard::enter(hwnd);
                            sync_surface_on_ui_thread(hwnd);
                        }
                    }
                }
            }
            hwnd
        },
        || {
            orig(
                dw_ex_style,
                lp_class_name,
                lp_window_name,
                dw_style,
                x,
                y,
                n_width,
                n_height,
                hwnd_parent,
                hmenu,
                hinstance,
                lp_param,
            )
        },
    )
}

unsafe extern "system" fn show_window_hook(hwnd: HWND, n_cmd_show: SHOW_WINDOW_CMD) -> BOOL {
    let orig: FnShowWindow = std::mem::transmute(ORIG_SHOW_WINDOW.load(Ordering::Acquire));
    guard_hook(
        "ShowWindow",
        || {
            if n_cmd_show != SW_HIDE && !hwnd.0.is_null() && is_glass_mode_active() {
                if let Some(_g) = OpenHookGuard::try_enter() {
                    let key = hwnd.0 as isize;
                    let has_surface = THREAD_SURFACES
                        .with(|m| m.try_borrow().map(|map| map.contains_key(&key)).unwrap_or(true));
                    if !has_surface && is_explorer_top_window_stack(hwnd) {
                        subclass_explorer_window_on_thread(hwnd);
                        if !should_exclude_explorer_hwnd(hwnd) {
                            let _cloak = CloakGuard::enter(hwnd);
                            let res = orig(hwnd, n_cmd_show);
                            if !should_exclude_explorer_hwnd(hwnd) {
                                sync_surface_on_ui_thread(hwnd);
                            }
                            return res;
                        }
                    }
                }
            }
            orig(hwnd, n_cmd_show)
        },
        || orig(hwnd, n_cmd_show),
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
        if let Some(proc) = GetProcAddress(user32, windows::core::s!("CreateWindowExW")) {
            if let Ok(orig) =
                MinHook::create_hook(proc as *mut c_void, create_window_ex_w_hook as *mut c_void)
            {
                ORIG_CREATE_WINDOW_EX_W.store(orig as usize, Ordering::Release);
            }
        }
        if let Some(proc) = GetProcAddress(user32, windows::core::s!("ShowWindow")) {
            if let Ok(orig) =
                MinHook::create_hook(proc as *mut c_void, show_window_hook as *mut c_void)
            {
                ORIG_SHOW_WINDOW.store(orig as usize, Ordering::Release);
            }
        }
    }
}

fn post_explorer_zsync_all() {
    if !is_glass_mode_active() {
        return;
    }
    let hwnds: Vec<isize> = match active_hwnds_lock().lock() {
        Ok(s) if !s.is_empty() => s.iter().copied().collect(),
        _ => return,
    };
    let msg = zsync_msg_id();
    for raw in hwnds {
        let hwnd = HWND(raw as *mut c_void);
        // SAFETY: Posting lightweight async Z-order sync message to active Explorer HWND.
        unsafe {
            if IsWindow(hwnd).as_bool() {
                let _ = PostMessageW(hwnd, msg, WPARAM(0), LPARAM(0));
            }
        }
    }
}

unsafe extern "system" fn shell_win_event_proc(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    id_object: i32,
    _id_child: i32,
    _id_event_thread: u32,
    _dwms_event_time: u32,
) {
    if id_object != 0 /* OBJID_WINDOW */ || hwnd.0.is_null() {
        return;
    }
    let host = HWND(EVENT_HOST_HWND.load(Ordering::Acquire) as *mut c_void);
    if matches!(event, EVENT_OBJECT_LOCATIONCHANGE | EVENT_OBJECT_SHOW | EVENT_OBJECT_HIDE)
        && GetAncestor(hwnd, GA_ROOT) != hwnd
    {
        return;
    }
    let mut name = [0u16; 64];
    let len = GetClassNameW(hwnd, &mut name).max(0) as usize;
    let class = &name[..len];
    if utf16_eq_ascii(class, "ExplorerGlassBackdropHost")
        || utf16_eq_ascii(class, "ExplorerGlassCaptionOverlay")
    {
        return;
    }
    let core_window = utf16_eq_ascii(class, "Windows.UI.Core.CoreWindow");
    match event {
        EVENT_SYSTEM_MOVESIZESTART
            if !host.0.is_null()
                && is_glass_mode_active()
                && (has_active_explorer_glass()
                    || crate::taskbar_glass::has_active_taskbar_glass()
                    || crate::uwp_shell_glass::is_any_uwp_flyout_visible()) =>
        {
            // Some window managers only report the final position of a drag.
            let _ = SetTimer(host, DRAG_FOLLOW_TIMER_ID, 16, None);
        }
        EVENT_SYSTEM_MOVESIZEEND if !host.0.is_null() => {
            let _ = KillTimer(host, DRAG_FOLLOW_TIMER_ID);
            crate::taskbar_glass::post_taskbar_state_refresh();
            if crate::uwp_shell_glass::is_any_uwp_flyout_visible() {
                post_uwp_backdrop_sync();
            }
        }
        EVENT_SYSTEM_FOREGROUND | EVENT_OBJECT_REORDER | EVENT_SYSTEM_MINIMIZEEND => {
            post_explorer_zsync_all();
            crate::taskbar_glass::post_taskbar_state_refresh();
            sync_uwp_and_update_timer(host, core_window && event == EVENT_SYSTEM_FOREGROUND);
        }
        EVENT_OBJECT_LOCATIONCHANGE => {
            if crate::tray_overflow_glass::is_overflow_window_class(hwnd) {
                crate::tray_overflow_glass::sync_tray_overflow_window(true);
            } else {
                if has_active_explorer_glass() {
                    post_explorer_zsync_all();
                }
                crate::taskbar_glass::post_taskbar_geometry_refresh();
                if crate::uwp_shell_glass::is_any_uwp_flyout_visible() {
                    post_uwp_backdrop_sync();
                }
            }
        }
        EVENT_OBJECT_SHOW => {
            if crate::tray_overflow_glass::is_overflow_window_class(hwnd) {
                crate::tray_overflow_glass::sync_tray_overflow_window(true);
            } else {
                if is_explorer_top_window_stack(hwnd) {
                    dispatch_sync_to_hwnd(hwnd, true);
                }
                post_explorer_zsync_all();
                crate::taskbar_glass::post_taskbar_state_refresh();
                sync_uwp_and_update_timer(host, core_window);
            }
        }
        EVENT_OBJECT_HIDE => {
            if crate::tray_overflow_glass::is_overflow_window_class(hwnd) {
                crate::tray_overflow_glass::sync_tray_overflow_window(true);
            } else {
                post_explorer_zsync_all();
                crate::taskbar_glass::post_taskbar_state_refresh();
                sync_uwp_and_update_timer(host, false);
            }
        }
        EVENT_OBJECT_CLOAKED_ID | EVENT_OBJECT_UNCLOAKED_ID => {
            if crate::tray_overflow_glass::is_overflow_window_class(hwnd) {
                crate::tray_overflow_glass::sync_tray_overflow_window(true);
            }
            crate::taskbar_glass::post_taskbar_geometry_refresh();
            sync_uwp_and_update_timer(host, core_window && event == EVENT_OBJECT_UNCLOAKED_ID);
        }
        EVENT_OBJECT_NAMECHANGE => {
            if is_explorer_top_window_stack(hwnd) {
                dispatch_sync_to_hwnd(hwnd, true);
            }
        }
        _ => {}
    }
}

unsafe extern "system" fn hotkey_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == uwp_sync_msg_id() {
        UWP_SYNC_PENDING.store(false, Ordering::Release);
        sync_uwp_and_update_timer(hwnd, false);
        return LRESULT(0);
    }
    if msg == idle_trim_msg_id() {
        let _ = SetTimer(hwnd, IDLE_TRIM_TIMER_ID, 8000, None);
        return LRESULT(0);
    }
    if msg == WM_TIMER && wparam.0 == IDLE_TRIM_TIMER_ID {
        let _ = KillTimer(hwnd, IDLE_TRIM_TIMER_ID);
        prune_dead_hwnds();
        let all_surfaces_detached = active_explorer_surface_count() == 0
            && crate::taskbar_glass::active_taskbar_surface_count() == 0
            && crate::tray_overflow_glass::active_overflow_surface_count() == 0
            && crate::uwp_shell_glass::active_uwp_surface_count() == 0;
        if !is_glass_mode_active() && all_surfaces_detached {
            reset_shared_glass_ctx();
        } else {
            trim_shared_glass_ctx();
        }
        return LRESULT(0);
    }
    if msg == WM_TIMER && wparam.0 == DRAG_FOLLOW_TIMER_ID {
        // A closed window may never send MOVESIZEEND. Stop the fast timer
        // as soon as the foreground thread leaves its move/size loop.
        let mut info = GUITHREADINFO {
            cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        if is_glass_mode_active() && GetGUIThreadInfo(0, &mut info).is_ok()
            && info.flags.contains(GUI_INMOVESIZE)
        {
            crate::taskbar_glass::post_taskbar_geometry_refresh();
            if crate::uwp_shell_glass::is_any_uwp_flyout_visible() {
                sync_uwp_and_update_timer(hwnd, false);
            }
        } else {
            let _ = KillTimer(hwnd, DRAG_FOLLOW_TIMER_ID);
        }
        return LRESULT(0);
    }
    if msg == WM_TIMER && wparam.0 == UWP_FOLLOW_TIMER_ID {
        sync_uwp_and_update_timer(hwnd, false);
        return LRESULT(0);
    }
    if msg == WM_HOTKEY && wparam.0 as i32 == KILLSWITCH_HOTKEY_ID {
        if !is_glass_disabled() {
            trigger_kill_switch("Ctrl+Alt+Shift+G emergency hotkey");
            sync_all_explorer_windows(true);
            crate::taskbar_glass::sync_all_taskbar_windows(true);
            crate::tray_overflow_glass::sync_tray_overflow_window(true);
            sync_uwp_and_update_timer(hwnd, false);
            // Defer dropping `SHARED_GFX_CTX` until queued UI-thread detaches complete.
            schedule_idle_trim();
        }
        return LRESULT(0);
    }
    if msg == WM_NCDESTROY {
        let _ = KillTimer(hwnd, IDLE_TRIM_TIMER_ID);
        let _ = KillTimer(hwnd, UWP_FOLLOW_TIMER_ID);
        let _ = KillTimer(hwnd, DRAG_FOLLOW_TIMER_ID);
        EVENT_HOST_HWND.store(0, Ordering::Release);
        let _ = UnregisterHotKey(hwnd, KILLSWITCH_HOTKEY_ID);
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

fn spawn_hotkey_and_winevent_thread() {
    let _ = std::thread::Builder::new()
        .name("ExplorerTags-GlassEvents".to_string())
        .spawn(|| {
            // SAFETY: Creating a dedicated hidden message-only window to host `RegisterHotKey`
            // and `WINEVENT_OUTOFCONTEXT` hooks with zero idle CPU polling.
            unsafe {
                let hinst = GetModuleHandleW(None).unwrap_or_default();
                let cls = windows::core::w!("ExplorerTagsGlassEventHost");
                let wc = WNDCLASSW {
                    lpfnWndProc: Some(hotkey_wnd_proc),
                    hInstance: hinst.into(),
                    lpszClassName: cls,
                    ..Default::default()
                };
                let _ = RegisterClassW(&wc);
                let host = CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    cls,
                    windows::core::w!(""),
                    WINDOW_STYLE(0),
                    0,
                    0,
                    0,
                    0,
                    None,
                    None,
                    hinst,
                    None,
                )
                .unwrap_or_default();

                if !host.0.is_null() {
                    EVENT_HOST_HWND.store(host.0 as usize, Ordering::Release);
                    let mods: HOT_KEY_MODIFIERS =
                        MOD_CONTROL | MOD_ALT | MOD_SHIFT | MOD_NOREPEAT;
                    let _ = RegisterHotKey(host, KILLSWITCH_HOTKEY_ID, mods, 'G' as u32);
                    sync_uwp_and_update_timer(host, true);
                }

                let hook_fg = SetWinEventHook(
                    EVENT_SYSTEM_FOREGROUND,
                    EVENT_SYSTEM_MINIMIZEEND,
                    None,
                    Some(shell_win_event_proc),
                    0,
                    0,
                    WINEVENT_OUTOFCONTEXT,
                );
                let hook_obj = SetWinEventHook(
                    EVENT_OBJECT_SHOW,
                    EVENT_OBJECT_NAMECHANGE,
                    None,
                    Some(shell_win_event_proc),
                    0,
                    0,
                    WINEVENT_OUTOFCONTEXT,
                );
                let hook_cloak = SetWinEventHook(
                    EVENT_OBJECT_CLOAKED_ID,
                    EVENT_OBJECT_UNCLOAKED_ID,
                    None,
                    Some(shell_win_event_proc),
                    0,
                    0,
                    WINEVENT_OUTOFCONTEXT,
                );

                let mut msg = MSG::default();
                while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }

                if !hook_fg.is_invalid() {
                    let _ = UnhookWinEvent(hook_fg);
                }
                if !hook_obj.is_invalid() {
                    let _ = UnhookWinEvent(hook_obj);
                }
                if !hook_cloak.is_invalid() {
                    let _ = UnhookWinEvent(hook_cloak);
                }
            }
        });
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
                update_fast_caches(&payload);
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
        update_fast_caches(&snap.payload);
        if let Ok(mut guard) = live_payload_lock().write() {
            *guard = snap.payload;
        }
        LAST_REVISION.store(snap.revision, Ordering::Release);
        return true;
    }
    false
}

pub fn start_glass_watcher_thread() {
    let _ = localized_control_panel_name();
    let _ = refresh_from_shm_if_changed();
    sync_all_explorer_windows(true);
    crate::taskbar_glass::sync_all_taskbar_windows(true);
    crate::tray_overflow_glass::sync_tray_overflow_window(true);
    spawn_hotkey_and_winevent_thread();

    let mut last_tb_diag_seq = current_glass_payload().diag_seq;
    let _ = std::thread::Builder::new()
        .name("ExplorerTags-GlassShmWatcher".to_string())
        .spawn(move || loop {
            // Block on the named event (10s fallback in idle, 500ms while diag capture is active) — 0% idle CPU.
            let wait_ms = if crate::glass_diag::is_diag_active() {
                500
            } else {
                10_000
            };
            let signaled = wait_for_glass_update(wait_ms);
            let changed = refresh_from_shm_if_changed() || signaled;
            crate::glass_diag::flush_if_expired();
            let cur_diag_seq = current_glass_payload().diag_seq;
            if cur_diag_seq != 0 && cur_diag_seq != last_tb_diag_seq {
                last_tb_diag_seq = cur_diag_seq;
                crate::taskbar_glass::sync_all_taskbar_windows(true);
                crate::taskbar_glass::flush_taskbar_diag_file();
            }
            if changed {
                sync_all_explorer_windows(true);
                crate::taskbar_glass::sync_all_taskbar_windows(true);
                crate::tray_overflow_glass::sync_tray_overflow_window(true);
                post_uwp_backdrop_sync();
                if !is_glass_mode_active() {
                    schedule_idle_trim();
                }
            } else if is_glass_mode_active() {
                // Recover a report published after the opening retry window,
                // even if focus has already moved to another application.
                let surfaces = current_glass_config().shell_surfaces;
                if (surfaces.start_menu || surfaces.search)
                    && explorer_tags_core::read_uwp_surface_reports().is_some_and(|(start, search)| {
                        (surfaces.start_menu && start.visible != 0)
                            || (surfaces.search && search.visible != 0)
                    })
                {
                    post_uwp_backdrop_sync();
                }
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_settingchange_filter_only_refreshes_wallpaper_on_spi_setdeskwallpaper() {
        assert!(should_refresh_wallpaper_on_settingchange(0x0014, 0));
        let env_wide: Vec<u16> = "Environment\0".encode_utf16().collect();
        let color_wide: Vec<u16> = "ImmersiveColorSet\0".encode_utf16().collect();
        assert!(!should_refresh_wallpaper_on_settingchange(
            0,
            env_wide.as_ptr() as isize
        ));
        assert!(!should_refresh_wallpaper_on_settingchange(
            0,
            color_wide.as_ptr() as isize
        ));
        assert!(!should_refresh_wallpaper_on_settingchange(0, 0));
        assert!(!should_refresh_wallpaper_on_settingchange(0x002F, 0));
        assert!(is_immersive_color_set_settingchange(
            0,
            color_wide.as_ptr() as isize
        ));
        assert!(!is_immersive_color_set_settingchange(
            0,
            env_wide.as_ptr() as isize
        ));
        // SPI_* notifications (`wParam != 0`) may carry non-string lParam values (e.g. RECT* or flags);
        // verify we return false immediately without dereferencing lParam.
        assert!(!is_immersive_color_set_settingchange(0x002F, 0x1));
        assert!(!is_immersive_color_set_settingchange(0x0014, 0xDEAD));
    }
}
