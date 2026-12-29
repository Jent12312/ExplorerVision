use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

use explorer_glass_core::{
    enable_taskbar_transparent_accent, GlassGraphicsContext, GlassSurface, HighlightEdge,
    TaskbarVisualState,
};
use explorer_tags_core::TagsStore;
use minhook::MinHook;
use windows::core::{w, PWSTR};
use windows::Win32::Foundation::{BOOL, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromWindow, RedrawWindow, HMONITOR, MONITORINFO,
    MONITOR_DEFAULTTONEAREST, RDW_ALLCHILDREN, RDW_FRAME, RDW_INVALIDATE,
};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, EnumWindows, GetClassNameW, GetForegroundWindow, GetWindow, GetWindowLongPtrW,
    GetWindowRect, GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible, IsZoomed,
    KillTimer, PostMessageW, RegisterWindowMessageW, SendMessageTimeoutW, SetTimer,
    SetWindowsHookExW, UnhookWindowsHookEx, CWPSTRUCT, GWL_EXSTYLE, GW_HWNDNEXT, HHOOK,
    SMTO_ABORTIFHUNG, SWP_HIDEWINDOW, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW,
    WH_CALLWNDPROC, WINDOWPOS, WM_DISPLAYCHANGE, WM_DPICHANGED, WM_DWMCOMPOSITIONCHANGED, WM_MOVE,
    WM_NCDESTROY, WM_SETTINGCHANGE, WM_SHOWWINDOW, WM_SIZE, WM_THEMECHANGED, WM_TIMER,
    WM_WINDOWPOSCHANGED, WM_WINDOWPOSCHANGING, WS_EX_TOOLWINDOW,
};

use crate::explorer_glass::{
    current_glass_config, current_glass_payload, existing_shared_glass_ctx, handle_glass_error,
    is_glass_mode_active, is_immersive_color_set_settingchange, refresh_cached_theme,
    schedule_idle_trim, shared_glass_ctx, should_refresh_wallpaper_on_settingchange,
};
use crate::safety::guard_hook;

const TASKBAR_SUBCLASS_ID: usize = 0x4547_5442; // "EGTB"
const TB_STATE_TIMER_ID: usize = 0x4547_5454; // "EGTT"
const WCA_ACCENT_POLICY: u32 = 19;
const ACCENT_ENABLE_TRANSPARENTGRADIENT: u32 = 2;

#[repr(C)]
#[derive(Clone, Copy)]
struct AccentPolicy {
    accent_state: u32,
    accent_flags: u32,
    gradient_color: u32,
    animation_id: u32,
}

#[repr(C)]
struct WindowCompositionAttribData {
    attrib: u32,
    pv_data: *mut c_void,
    cb_data: usize,
}

type FnSetWindowCompositionAttribute =
    unsafe extern "system" fn(HWND, *mut WindowCompositionAttribData) -> BOOL;

static ORIG_SET_WCA: AtomicUsize = AtomicUsize::new(0);
static ACTIVE_TASKBAR_HWNDS: OnceLock<Mutex<HashSet<isize>>> = OnceLock::new();
static SUBCLASSED_TASKBAR_HWNDS: OnceLock<Mutex<HashSet<isize>>> = OnceLock::new();
static TB_SYNC_MSG_ID: OnceLock<u32> = OnceLock::new();
const TB_QUEUED_REFRESH: usize = 1;
static TB_PENDING: OnceLock<Mutex<HashMap<isize, Refresh>>> = OnceLock::new();

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Refresh {
    Geometry,
    State,
}

fn pending_refreshes() -> &'static Mutex<HashMap<isize, Refresh>> {
    TB_PENDING.get_or_init(|| Mutex::new(HashMap::new()))
}

// Keep at most one posted message per monitor. A later move must never downgrade
// a pending foreground/state change.
fn queue_refresh(pending: &mut HashMap<isize, Refresh>, key: isize, kind: Refresh) -> bool {
    if let Some(old) = pending.get_mut(&key) {
        if kind == Refresh::State {
            *old = kind;
        }
        return false;
    }
    pending.insert(key, kind);
    true
}
static TB_DIAG_SNAPSHOTS: OnceLock<Mutex<HashMap<isize, String>>> = OnceLock::new();

thread_local! {
    static TB_SURFACES: RefCell<HashMap<isize, GlassSurface>> = RefCell::new(HashMap::new());
    static TB_APPLIED_STATE: RefCell<HashMap<isize, (u64, bool, TaskbarVisualState, HighlightEdge)>> =
        RefCell::new(HashMap::new());
    static IN_TASKBAR_ACCENT_OP: Cell<bool> = const { Cell::new(false) };
    static IN_TB_OP: Cell<bool> = const { Cell::new(false) };
}

pub fn active_taskbar_surface_count() -> usize {
    active_taskbars_lock()
        .lock()
        .map(|s| s.len())
        .unwrap_or(0)
}

pub fn has_active_taskbar_glass() -> bool {
    active_taskbar_surface_count() > 0
}

struct TbOpGuard;

impl TbOpGuard {
    fn try_enter() -> Option<Self> {
        IN_TB_OP.with(|flag| {
            if flag.get() {
                None
            } else {
                flag.set(true);
                Some(Self)
            }
        })
    }
}

impl Drop for TbOpGuard {
    fn drop(&mut self) {
        IN_TB_OP.with(|flag| flag.set(false));
    }
}

fn active_taskbars_lock() -> &'static Mutex<HashSet<isize>> {
    ACTIVE_TASKBAR_HWNDS.get_or_init(|| Mutex::new(HashSet::new()))
}

fn subclassed_taskbars_lock() -> &'static Mutex<HashSet<isize>> {
    SUBCLASSED_TASKBAR_HWNDS.get_or_init(|| Mutex::new(HashSet::new()))
}

fn tb_diag_lock() -> &'static Mutex<HashMap<isize, String>> {
    TB_DIAG_SNAPSHOTS.get_or_init(|| Mutex::new(HashMap::new()))
}

pub fn dump_taskbar_diag_lines() -> Vec<String> {
    let mut lines: Vec<String> = tb_diag_lock()
        .lock()
        .map(|m| m.values().cloned().collect())
        .unwrap_or_default();
    lines.sort();
    lines
}

fn preview_state_from_u8(v: u8) -> TaskbarVisualState {
    match v {
        0 => TaskbarVisualState::Desktop,
        1 => TaskbarVisualState::Normal,
        2 => TaskbarVisualState::Maximized,
        _ => TaskbarVisualState::StartOrSearch,
    }
}

unsafe fn query_window_band(hwnd: HWND) -> u32 {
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

unsafe fn record_tb_diag(
    hwnd: HWND,
    backdrop_hwnd: HWND,
    attach_res: &str,
    tb_state: TaskbarVisualState,
    preview_override: Option<u8>,
    per_state: bool,
    style: &explorer_glass_core::SurfaceStyle,
    apply_err: Option<&str>,
) {
    let key = hwnd.0 as isize;
    let tb_cls = get_window_class(hwnd);
    let tb_ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
    let tb_vis = IsWindowVisible(hwnd).as_bool();
    let tb_band = query_window_band(hwnd);
    let mut tb_rc = RECT::default();
    let _ = GetWindowRect(hwnd, &mut tb_rc);
    let tb_next = GetWindow(hwnd, GW_HWNDNEXT).unwrap_or_default();
    let tb_next_cls = if tb_next.0.is_null() {
        "NULL".to_string()
    } else {
        get_window_class(tb_next)
    };
    let (bd_ex, bd_vis, bd_band, bd_rc) = if backdrop_hwnd.0.is_null() {
        (0, false, 0, RECT::default())
    } else {
        let mut r = RECT::default();
        let _ = GetWindowRect(backdrop_hwnd, &mut r);
        (
            GetWindowLongPtrW(backdrop_hwnd, GWL_EXSTYLE),
            IsWindowVisible(backdrop_hwnd).as_bool(),
            query_window_band(backdrop_hwnd),
            r,
        )
    };
    let line = format!(
        "tb=0x{key:X}({tb_cls}) vis={tb_vis} band={tb_band} rect=({},{},{},{}) ex=0x{tb_ex:X} next=0x{:X}({tb_next_cls}) backdrop=0x{:X} bd_vis={bd_vis} bd_band={bd_band} bd_rect=({},{},{},{}) bd_ex=0x{bd_ex:X} attach={attach_res} per_state={per_state} state={tb_state:?} preview={preview_override:?} blur={:.1} tint_op={:.2} noise={:.2} hl={:.2} apply_err={}",
        tb_rc.left,
        tb_rc.top,
        tb_rc.right,
        tb_rc.bottom,
        tb_next.0 as usize,
        backdrop_hwnd.0 as usize,
        bd_rc.left,
        bd_rc.top,
        bd_rc.right,
        bd_rc.bottom,
        style.blur_radius,
        style.tint.opacity,
        style.noise_intensity,
        style.highlight_opacity,
        apply_err.unwrap_or("none"),
    );
    if let Ok(mut map) = tb_diag_lock().lock() {
        map.insert(key, line);
    }
    if crate::glass_diag::is_diag_active() {
        flush_taskbar_diag_file();
    }
}

pub fn flush_taskbar_diag_file() {
    let lines = dump_taskbar_diag_lines();
    if lines.is_empty() {
        return;
    }
    let report = lines.join("\n");
    let dir = TagsStore::app_data_dir();
    let _ = std::fs::create_dir_all(&dir);
    let _ = std::fs::write(dir.join("taskbar_diag.log"), report.as_bytes());
}

fn tb_sync_msg_id() -> u32 {
    *TB_SYNC_MSG_ID.get_or_init(|| unsafe {
        RegisterWindowMessageW(w!("ExplorerTagsTaskbarGlassSyncMsg"))
    })
}

pub fn is_taskbar_glass_active() -> bool {
    is_glass_mode_active() && current_glass_config().taskbar.enabled
}

fn is_hwnd_active_glass_taskbar(hwnd: HWND) -> bool {
    if hwnd.0.is_null() || !is_taskbar_glass_active() {
        return false;
    }
    active_taskbars_lock()
        .lock()
        .map(|s| s.contains(&(hwnd.0 as isize)))
        .unwrap_or(false)
}

pub fn detect_taskbar_edge(tb_rc: RECT, mon_rc: RECT) -> HighlightEdge {
    let w = (tb_rc.right - tb_rc.left).abs();
    let h = (tb_rc.bottom - tb_rc.top).abs();
    if h >= w {
        let mid_x = (tb_rc.left + tb_rc.right) / 2;
        let mon_mid_x = (mon_rc.left + mon_rc.right) / 2;
        if mid_x <= mon_mid_x {
            HighlightEdge::Right
        } else {
            HighlightEdge::Left
        }
    } else {
        let mid_y = (tb_rc.top + tb_rc.bottom) / 2;
        let mon_mid_y = (mon_rc.top + mon_rc.bottom) / 2;
        if mid_y <= mon_mid_y {
            HighlightEdge::Bottom
        } else {
            HighlightEdge::Top
        }
    }
}

pub fn is_start_or_search_exe(exe_basename: &str) -> bool {
    exe_basename.eq_ignore_ascii_case("startmenuexperiencehost.exe")
        || exe_basename.eq_ignore_ascii_case("searchapp.exe")
        || exe_basename.eq_ignore_ascii_case("searchui.exe")
        || exe_basename.eq_ignore_ascii_case("shellexperiencehost.exe")
}

pub fn classify_taskbar_state(
    start_or_search: bool,
    has_maximized: bool,
    has_normal: bool,
) -> TaskbarVisualState {
    if start_or_search {
        TaskbarVisualState::StartOrSearch
    } else if has_maximized {
        TaskbarVisualState::Maximized
    } else if has_normal {
        TaskbarVisualState::Normal
    } else {
        TaskbarVisualState::Desktop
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

unsafe fn get_window_class(hwnd: HWND) -> String {
    let mut cls = [0u16; 64];
    let len = GetClassNameW(hwnd, &mut cls);
    if len <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&cls[..len as usize])
}

unsafe fn is_taskbar_top_window(hwnd: HWND) -> bool {
    if hwnd.0.is_null() {
        return false;
    }
    let mut pid = 0u32;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    if pid != std::process::id() {
        return false;
    }
    let mut cls = [0u16; 64];
    let len = GetClassNameW(hwnd, &mut cls);
    if len <= 0 {
        return false;
    }
    let slice = &cls[..len as usize];
    utf16_eq_ascii(slice, "Shell_TrayWnd") || utf16_eq_ascii(slice, "Shell_SecondaryTrayWnd")
}

unsafe fn is_window_cloaked(hwnd: HWND) -> bool {
    let mut cloaked = 0u32;
    let hr = DwmGetWindowAttribute(
        hwnd,
        DWMWA_CLOAKED,
        &mut cloaked as *mut u32 as *mut c_void,
        std::mem::size_of::<u32>() as u32,
    );
    hr.is_ok() && cloaked != 0
}

pub(crate) unsafe fn get_process_basename_for_hwnd(hwnd: HWND) -> Option<String> {
    let mut pid = 0u32;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    if pid == 0 {
        return None;
    }
    let Ok(proc_h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
        return None;
    };
    let mut buf = [0u16; 260];
    let mut size = buf.len() as u32;
    let ok = QueryFullProcessImageNameW(
        proc_h,
        PROCESS_NAME_WIN32,
        PWSTR(buf.as_mut_ptr()),
        &mut size,
    )
    .is_ok();
    let _ = windows::Win32::Foundation::CloseHandle(proc_h);
    if !ok || size == 0 {
        return None;
    }
    let full = String::from_utf16_lossy(&buf[..size as usize]);
    Some(full.rsplit(['\\', '/']).next().unwrap_or(&full).to_string())
}

struct EnumMonitorState {
    target_monitor: HMONITOR,
    has_maximized: bool,
    has_normal: bool,
}

unsafe extern "system" fn enum_monitor_windows_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let state = &mut *(lparam.0 as *mut EnumMonitorState);
    if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
        return BOOL(1);
    }
    let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
    if (ex & (WS_EX_TOOLWINDOW.0 as isize)) != 0 {
        return BOOL(1);
    }
    if is_window_cloaked(hwnd) {
        return BOOL(1);
    }
    let mut rc = RECT::default();
    if GetWindowRect(hwnd, &mut rc).is_err() || rc.right <= rc.left || rc.bottom <= rc.top {
        return BOOL(1);
    }
    let mut cls = [0u16; 64];
    let len = GetClassNameW(hwnd, &mut cls);
    if len > 0 {
        let slice = &cls[..len as usize];
        if utf16_eq_ascii(slice, "Progman")
            || utf16_eq_ascii(slice, "WorkerW")
            || utf16_eq_ascii(slice, "Shell_TrayWnd")
            || utf16_eq_ascii(slice, "Shell_SecondaryTrayWnd")
            || utf16_eq_ascii(slice, "ExplorerGlassBackdropHost")
            || utf16_eq_ascii(slice, "ExplorerGlassCaptionOverlay")
        {
            return BOOL(1);
        }
    }
    let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
    if mon != state.target_monitor {
        return BOOL(1);
    }
    if IsZoomed(hwnd).as_bool() {
        state.has_maximized = true;
    } else {
        state.has_normal = true;
    }
    BOOL(1)
}

unsafe fn detect_taskbar_edge_only(tb_hwnd: HWND) -> HighlightEdge {
    let _dpi = explorer_glass_core::DpiContextGuard::enter_pm_v2();
    let hmon = MonitorFromWindow(tb_hwnd, MONITOR_DEFAULTTONEAREST);
    let mut mi = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let mut tb_rc = RECT::default();
    if GetMonitorInfoW(hmon, &mut mi).as_bool() && GetWindowRect(tb_hwnd, &mut tb_rc).is_ok() {
        detect_taskbar_edge(tb_rc, mi.rcMonitor)
    } else {
        HighlightEdge::Top
    }
}

unsafe fn evaluate_taskbar_state(tb_hwnd: HWND) -> (TaskbarVisualState, HighlightEdge) {
    let _dpi = explorer_glass_core::DpiContextGuard::enter_pm_v2();
    let hmon = MonitorFromWindow(tb_hwnd, MONITOR_DEFAULTTONEAREST);
    let mut mi = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let mut tb_rc = RECT::default();
    let edge = if GetMonitorInfoW(hmon, &mut mi).as_bool()
        && GetWindowRect(tb_hwnd, &mut tb_rc).is_ok()
    {
        detect_taskbar_edge(tb_rc, mi.rcMonitor)
    } else {
        HighlightEdge::Top
    };

    let fg = GetForegroundWindow();
    let mut start_or_search = false;
    if !fg.0.is_null()
        && IsWindowVisible(fg).as_bool()
        && !is_window_cloaked(fg)
        && MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST) == hmon
    {
        if let Some(exe) = get_process_basename_for_hwnd(fg) {
            if is_start_or_search_exe(&exe) {
                start_or_search = true;
            }
        }
    }

    let mut enum_state = EnumMonitorState {
        target_monitor: hmon,
        has_maximized: false,
        has_normal: false,
    };
    let _ = EnumWindows(
        Some(enum_monitor_windows_proc),
        LPARAM(&mut enum_state as *mut EnumMonitorState as isize),
    );

    let state = classify_taskbar_state(
        start_or_search,
        enum_state.has_maximized,
        enum_state.has_normal,
    );
    (state, edge)
}

unsafe fn with_tb_surface_mut<F: FnOnce(&GlassGraphicsContext, &mut GlassSurface)>(
    key: isize,
    f: F,
) {
    let Some(_op_guard) = TbOpGuard::try_enter() else {
        return;
    };
    let Some(ctx_arc) = existing_shared_glass_ctx() else {
        return;
    };
    TB_SURFACES.with(|map_cell| {
        let Ok(mut map) = map_cell.try_borrow_mut() else {
            return;
        };
        if let Some(surf) = map.get_mut(&key) {
            f(&ctx_arc, surf);
        }
    });
}

unsafe fn sync_taskbar_on_ui_thread(hwnd: HWND, force_style: bool) {
    let Some(_op_guard) = TbOpGuard::try_enter() else {
        return;
    };
    let key = hwnd.0 as isize;
    let active = is_taskbar_glass_active();

    if !active {
        let _ = KillTimer(hwnd, TB_STATE_TIMER_ID);
        if let Ok(mut pending) = pending_refreshes().lock() {
            pending.remove(&key);
        }
        if let Ok(mut set) = active_taskbars_lock().lock() {
            set.remove(&key);
        }
        let removed = TB_SURFACES
            .with(|map| map.try_borrow_mut().ok().and_then(|mut m| m.remove(&key)));
        let _ = TB_APPLIED_STATE
            .with(|map| map.try_borrow_mut().ok().and_then(|mut m| m.remove(&key)));
        if let Some(mut surf) = removed {
            IN_TASKBAR_ACCENT_OP.with(|f| f.set(true));
            if let Some(ctx) = existing_shared_glass_ctx() {
                surf.detach(&ctx);
            }
            // Drop without marking target destroyed so `GlassSurface::drop` still restores
            // the native taskbar accent even if the shared context was already reset.
            drop(surf);
            IN_TASKBAR_ACCENT_OP.with(|f| f.set(false));
            let _ = RedrawWindow(hwnd, None, None, RDW_FRAME | RDW_INVALIDATE | RDW_ALLCHILDREN);
            schedule_idle_trim();
        }
        return;
    }

    if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
        return;
    }

    let payload = current_glass_payload();
    let is_dark = crate::explorer_glass::cached_is_dark();
    let (detected_state, edge) = if payload.config.taskbar.per_state_profiles {
        evaluate_taskbar_state(hwnd)
    } else {
        (TaskbarVisualState::Normal, detect_taskbar_edge_only(hwnd))
    };
    let tb_state = payload
        .preview_taskbar_state
        .map(preview_state_from_u8)
        .unwrap_or(detected_state);
    let style = payload.config.taskbar_surface_style(tb_state, is_dark, edge);
    let diag_active = crate::glass_diag::is_diag_active();

    let Some(ctx_arc) = shared_glass_ctx() else {
        return;
    };
    let ctx: &GlassGraphicsContext = &ctx_arc;

    let exists = TB_SURFACES
        .with(|map_cell| map_cell.try_borrow().map(|m| m.contains_key(&key)).unwrap_or(false));

    if exists {
        let applied = TB_APPLIED_STATE.with(|st| {
            st.try_borrow()
                .ok()
                .and_then(|m| m.get(&key).copied())
        });
        let next_key = (payload.revision, is_dark, tb_state, edge);
        if force_style || applied != Some(next_key) {
            let config_changed = applied.map(|a| a.0) != Some(payload.revision);
            let anim_ms = if config_changed || payload.preview_taskbar_state.is_some() {
                None
            } else {
                Some(payload.config.taskbar.animation_ms)
            };
            IN_TASKBAR_ACCENT_OP.with(|f| f.set(true));
            enable_taskbar_transparent_accent(hwnd);
            IN_TASKBAR_ACCENT_OP.with(|f| f.set(false));
            let mut backdrop_h = HWND::default();
            let mut apply_err: Option<String> = None;
            let mut device_lost = false;
            TB_SURFACES.with(|map_cell| {
                if let Ok(mut map) = map_cell.try_borrow_mut() {
                    if let Some(surf) = map.get_mut(&key) {
                        backdrop_h = surf.backdrop_hwnd();
                        if let Err(e) = surf.apply_style(ctx, &style, anim_ms) {
                            device_lost |= handle_glass_error(&e);
                            apply_err = Some(format!("apply_style:{e}"));
                        }
                        if !device_lost {
                            if let Err(e) = surf.ensure_z_order(ctx) {
                                device_lost |= handle_glass_error(&e);
                                apply_err.get_or_insert_with(|| format!("z_order:{e}"));
                            }
                        }
                    }
                    if device_lost {
                        map.remove(&key);
                    }
                }
            });
            if device_lost {
                let _ = TB_APPLIED_STATE
                    .with(|st| st.try_borrow_mut().ok().and_then(|mut m| m.remove(&key)));
                let _ = PostMessageW(hwnd, tb_sync_msg_id(), WPARAM(1), LPARAM(0));
                return;
            }
            if diag_active {
                record_tb_diag(
                    hwnd,
                    backdrop_h,
                    "existing",
                    tb_state,
                    payload.preview_taskbar_state,
                    payload.config.taskbar.per_state_profiles,
                    &style,
                    apply_err.as_deref(),
                );
            }
            TB_APPLIED_STATE.with(|st| {
                if let Ok(mut m) = st.try_borrow_mut() {
                    m.insert(key, next_key);
                }
            });
        } else {
            let mut device_lost = false;
            TB_SURFACES.with(|map_cell| {
                if let Ok(mut map) = map_cell.try_borrow_mut() {
                    if let Some(surf) = map.get_mut(&key) {
                        if let Err(e) = surf.ensure_z_order(ctx) {
                            device_lost |= handle_glass_error(&e);
                        }
                    }
                    if device_lost {
                        map.remove(&key);
                    }
                }
            });
            if device_lost {
                let _ = TB_APPLIED_STATE
                    .with(|st| st.try_borrow_mut().ok().and_then(|mut m| m.remove(&key)));
                let _ = PostMessageW(hwnd, tb_sync_msg_id(), WPARAM(1), LPARAM(0));
                return;
            }
        }
        if payload.preview_taskbar_state.is_some() {
            let _ = SetTimer(hwnd, TB_STATE_TIMER_ID, 1500, None);
        } else {
            let _ = KillTimer(hwnd, TB_STATE_TIMER_ID);
        }
    } else {
        IN_TASKBAR_ACCENT_OP.with(|f| f.set(true));
        let attached = GlassSurface::attach_taskbar(ctx, hwnd, &payload.capability, &style);
        IN_TASKBAR_ACCENT_OP.with(|f| f.set(false));
        match attached {
            Ok(surf) => {
                let backdrop_h = surf.backdrop_hwnd();
                if diag_active {
                    record_tb_diag(
                        hwnd,
                        backdrop_h,
                        "ok",
                        tb_state,
                        payload.preview_taskbar_state,
                        payload.config.taskbar.per_state_profiles,
                        &style,
                        None,
                    );
                }
                TB_SURFACES.with(|map_cell| {
                    if let Ok(mut map) = map_cell.try_borrow_mut() {
                        map.insert(key, surf);
                    }
                });
                TB_APPLIED_STATE.with(|st| {
                    if let Ok(mut m) = st.try_borrow_mut() {
                        m.insert(key, (payload.revision, is_dark, tb_state, edge));
                    }
                });
                if let Ok(mut set) = active_taskbars_lock().lock() {
                    set.insert(key);
                }
                if payload.preview_taskbar_state.is_some() {
                    let _ = SetTimer(hwnd, TB_STATE_TIMER_ID, 1500, None);
                }
                let _ = RedrawWindow(hwnd, None, None, RDW_FRAME | RDW_INVALIDATE | RDW_ALLCHILDREN);
            }
            Err(err) => {
                handle_glass_error(&err);
                if diag_active {
                    let err_msg = format!("err:{err}");
                    record_tb_diag(
                        hwnd,
                        HWND::default(),
                        &err_msg,
                        tb_state,
                        payload.preview_taskbar_state,
                        payload.config.taskbar.per_state_profiles,
                        &style,
                        None,
                    );
                }
            }
        }
    }
}

unsafe extern "system" fn taskbar_glass_subclass_proc(
    hwnd: HWND,
    umsg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _uid: usize,
    _ref_data: usize,
) -> LRESULT {
    guard_hook(
        "taskbar_glass_subclass",
        || {
            let key = hwnd.0 as isize;
            if umsg == tb_sync_msg_id() {
                if wparam.0 == TB_QUEUED_REFRESH {
                    let request = pending_refreshes().lock().ok().and_then(|mut p| p.remove(&key));
                    match request {
                        Some(Refresh::Geometry) => with_tb_surface_mut(key, |ctx, surf| {
                            // Moving a window changes the shared visual's coordinates.
                            // Skip profile detection, accent changes and style animation.
                            let _ = surf.ensure_z_order(ctx);
                        }),
                        Some(Refresh::State) => sync_taskbar_on_ui_thread(hwnd, false),
                        None => {}
                    }
                } else {
                    sync_taskbar_on_ui_thread(hwnd, true);
                }
                return LRESULT(0);
            }

            if umsg == WM_TIMER && wparam.0 == TB_STATE_TIMER_ID {
                let _ = KillTimer(hwnd, TB_STATE_TIMER_ID);
                sync_taskbar_on_ui_thread(hwnd, false);
                return LRESULT(0);
            } else if umsg == WM_WINDOWPOSCHANGING && lparam.0 != 0 {
                let wp = &*(lparam.0 as *const WINDOWPOS);
                let moved = (wp.flags & SWP_NOMOVE).0 == 0;
                let sized = (wp.flags & SWP_NOSIZE).0 == 0;
                if moved && sized {
                    with_tb_surface_mut(key, |ctx, surf| {
                        let _ = surf.sync_bounds_fast(ctx, (wp.x, wp.y), (wp.cx, wp.cy));
                    });
                } else if sized {
                    let mut wr = RECT::default();
                    if GetWindowRect(hwnd, &mut wr).is_ok() {
                        with_tb_surface_mut(key, |ctx, surf| {
                            let _ = surf.sync_bounds_fast(ctx, (wr.left, wr.top), (wp.cx, wp.cy));
                        });
                    }
                } else if moved {
                    with_tb_surface_mut(key, |ctx, surf| {
                        let _ = surf.sync_position_fast(ctx, (wp.x, wp.y));
                    });
                }
            } else if umsg == WM_WINDOWPOSCHANGED && lparam.0 != 0 {
                let wp = &*(lparam.0 as *const WINDOWPOS);
                let size_or_vis = (wp.flags & SWP_NOSIZE).0 == 0
                    || (wp.flags & SWP_SHOWWINDOW).0 != 0
                    || (wp.flags & SWP_HIDEWINDOW).0 != 0;
                let z_changed = (wp.flags & SWP_NOZORDER).0 == 0;
                if size_or_vis {
                    with_tb_surface_mut(key, |ctx, surf| {
                        let _ = surf.sync_window_geometry_opts(ctx, hwnd, true, false);
                    });
                } else {
                    if (wp.flags & SWP_NOMOVE).0 == 0 {
                        with_tb_surface_mut(key, |ctx, surf| {
                            let _ = surf.sync_position_fast(ctx, (wp.x, wp.y));
                        });
                    }
                    if z_changed {
                        with_tb_surface_mut(key, |ctx, surf| {
                            let _ = surf.ensure_z_order(ctx);
                        });
                    }
                }
            } else if umsg == WM_MOVE {
                let mut wr = RECT::default();
                if GetWindowRect(hwnd, &mut wr).is_ok() {
                    with_tb_surface_mut(key, |ctx, surf| {
                        let _ = surf.sync_position_fast(ctx, (wr.left, wr.top));
                    });
                }
            } else if umsg == WM_DISPLAYCHANGE || umsg == WM_DPICHANGED {
                let res = DefSubclassProc(hwnd, umsg, wparam, lparam);
                with_tb_surface_mut(key, |ctx, surf| {
                    let _ = surf.refresh_wallpaper(ctx);
                    let _ = surf.sync_window_geometry_opts(ctx, hwnd, true, true);
                });
                sync_taskbar_on_ui_thread(hwnd, true);
                return res;
            } else if umsg == WM_SIZE || umsg == WM_SHOWWINDOW {
                let refresh_z = umsg == WM_SHOWWINDOW;
                with_tb_surface_mut(key, |ctx, surf| {
                    let _ = surf.sync_window_geometry_opts(ctx, hwnd, refresh_z, false);
                });
                sync_taskbar_on_ui_thread(hwnd, false);
            } else if umsg == WM_SETTINGCHANGE {
                let wp_changed = should_refresh_wallpaper_on_settingchange(wparam.0, lparam.0);
                let theme_changed = is_immersive_color_set_settingchange(wparam.0, lparam.0);
                if wp_changed {
                    with_tb_surface_mut(key, |ctx, surf| {
                        let _ = surf.refresh_wallpaper(ctx);
                    });
                }
                if theme_changed {
                    refresh_cached_theme();
                    TB_APPLIED_STATE.with(|st| {
                        if let Ok(mut m) = st.try_borrow_mut() {
                            m.remove(&key);
                        }
                    });
                    sync_taskbar_on_ui_thread(hwnd, true);
                }
            } else if umsg == WM_THEMECHANGED || umsg == WM_DWMCOMPOSITIONCHANGED {
                refresh_cached_theme();
                TB_APPLIED_STATE.with(|st| {
                    if let Ok(mut m) = st.try_borrow_mut() {
                        m.remove(&key);
                    }
                });
                sync_taskbar_on_ui_thread(hwnd, true);
            } else if umsg == WM_NCDESTROY {
                let _ = KillTimer(hwnd, TB_STATE_TIMER_ID);
                if let Ok(mut pending) = pending_refreshes().lock() {
                    pending.remove(&key);
                }
                let removed = TB_SURFACES
                    .with(|map| map.try_borrow_mut().ok().and_then(|mut m| m.remove(&key)));
                let _ = TB_APPLIED_STATE
                    .with(|map| map.try_borrow_mut().ok().and_then(|mut m| m.remove(&key)));
                if let Some(mut surf) = removed {
                    if let Some(ctx) = existing_shared_glass_ctx() {
                        surf.detach_on_destroy(&ctx);
                    } else {
                        surf.mark_target_destroyed();
                    }
                }
                if let Ok(mut set) = active_taskbars_lock().lock() {
                    set.remove(&key);
                }
                if let Ok(mut set) = subclassed_taskbars_lock().lock() {
                    set.remove(&key);
                }
                let _ = RemoveWindowSubclass(hwnd, Some(taskbar_glass_subclass_proc), TASKBAR_SUBCLASS_ID);
            }

            DefSubclassProc(hwnd, umsg, wparam, lparam)
        },
        || DefSubclassProc(hwnd, umsg, wparam, lparam),
    )
}

unsafe extern "system" fn one_shot_tb_callwnd_hook(
    code: i32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if code >= 0 && lparam.0 != 0 {
        let cwp = &*(lparam.0 as *const CWPSTRUCT);
        if cwp.message == tb_sync_msg_id() {
            let key = cwp.hwnd.0 as isize;
            let already = subclassed_taskbars_lock()
                .lock()
                .map(|s| s.contains(&key))
                .unwrap_or(false);
            if !already {
                let _ = SetWindowSubclass(
                    cwp.hwnd,
                    Some(taskbar_glass_subclass_proc),
                    TASKBAR_SUBCLASS_ID,
                    0,
                );
                if let Ok(mut set) = subclassed_taskbars_lock().lock() {
                    set.insert(key);
                }
            }
        }
    }
    CallNextHookEx(HHOOK::default(), code, wparam, lparam)
}

unsafe fn dispatch_sync_to_taskbar(hwnd: HWND, force_sync: bool) {
    let key = hwnd.0 as isize;
    let already_subclassed = subclassed_taskbars_lock()
        .lock()
        .map(|s| s.contains(&key))
        .unwrap_or(false);

    let needs_attach = is_taskbar_glass_active()
        && IsWindowVisible(hwnd).as_bool()
        && !IsIconic(hwnd).as_bool()
        && !active_taskbars_lock().lock().map(|s| s.contains(&key)).unwrap_or(true);

    if already_subclassed && !force_sync && !needs_attach {
        return;
    }

    let msg = tb_sync_msg_id();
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
    if let Ok(hook) = SetWindowsHookExW(WH_CALLWNDPROC, Some(one_shot_tb_callwnd_hook), None, tid) {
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

unsafe extern "system" fn enum_sync_taskbar_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    if is_taskbar_top_window(hwnd) {
        dispatch_sync_to_taskbar(hwnd, lparam.0 != 0);
    }
    BOOL(1)
}

pub fn post_taskbar_state_refresh() {
    post_taskbar_refresh(Refresh::State);
}

pub fn post_taskbar_geometry_refresh() {
    post_taskbar_refresh(Refresh::Geometry);
}

fn post_taskbar_refresh(kind: Refresh) {
    if !is_taskbar_glass_active() {
        return;
    }
    let msg = tb_sync_msg_id();
    let hwnds: Vec<isize> = active_taskbars_lock()
        .lock()
        .map(|s| s.iter().copied().collect())
        .unwrap_or_default();
    for raw in hwnds {
        let hwnd = HWND(raw as *mut c_void);
        let Ok(mut pending) = pending_refreshes().lock() else { return };
        if !queue_refresh(&mut pending, raw, kind) {
            continue;
        }
        // SAFETY: Asynchronous post to an active taskbar. On failure allow the next event to retry.
        if unsafe {
            windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                hwnd, msg, WPARAM(TB_QUEUED_REFRESH), LPARAM(0),
            )
        }.is_err() {
            pending.remove(&raw);
        }
    }
}

pub fn sync_all_taskbar_windows(force_sync: bool) {
    unsafe {
        if let Ok(mut set) = active_taskbars_lock().lock() {
            set.retain(|&raw| IsWindow(HWND(raw as *mut c_void)).as_bool());
        }
        if let Ok(mut set) = subclassed_taskbars_lock().lock() {
            set.retain(|&raw| IsWindow(HWND(raw as *mut c_void)).as_bool());
        }
        let _ = EnumWindows(
            Some(enum_sync_taskbar_proc),
            LPARAM(if force_sync { 1 } else { 0 }),
        );
    }
}

unsafe extern "system" fn set_wca_hook(
    hwnd: HWND,
    p_data: *mut WindowCompositionAttribData,
) -> BOOL {
    let orig_addr = ORIG_SET_WCA.load(Ordering::Acquire);
    let call_orig = |h: HWND, d: *mut WindowCompositionAttribData| -> BOOL {
        if orig_addr == 0 {
            return BOOL(0);
        }
        let f: FnSetWindowCompositionAttribute = std::mem::transmute(orig_addr);
        f(h, d)
    };
    guard_hook(
        "SetWindowCompositionAttribute",
        || {
            let protect_tb = !IN_TASKBAR_ACCENT_OP.with(|f| f.get())
                && is_hwnd_active_glass_taskbar(hwnd);
            let protect_ov = !crate::tray_overflow_glass::in_overflow_accent_op()
                && crate::tray_overflow_glass::is_hwnd_active_overflow(hwnd);
            if (protect_tb || protect_ov)
                && !p_data.is_null()
                && (*p_data).attrib == WCA_ACCENT_POLICY
                && !(*p_data).pv_data.is_null()
                && (*p_data).cb_data >= std::mem::size_of::<AccentPolicy>()
            {
                let mut policy = if protect_tb {
                    AccentPolicy {
                        accent_state: ACCENT_ENABLE_TRANSPARENTGRADIENT,
                        accent_flags: 2,
                        gradient_color: 0,
                        animation_id: 0,
                    }
                } else {
                    AccentPolicy {
                        accent_state: 0, // ACCENT_DISABLED: keep per-pixel alpha active on NotifyIconOverflowWindow
                        accent_flags: 0,
                        gradient_color: 0,
                        animation_id: 0,
                    }
                };
                let mut local_data = WindowCompositionAttribData {
                    attrib: WCA_ACCENT_POLICY,
                    pv_data: &mut policy as *mut AccentPolicy as *mut c_void,
                    cb_data: std::mem::size_of::<AccentPolicy>(),
                };
                return call_orig(hwnd, &mut local_data);
            }
            call_orig(hwnd, p_data)
        },
        || call_orig(hwnd, p_data),
    )
}

pub unsafe fn install_taskbar_glass_hooks() {
    if let Ok(user32) = GetModuleHandleW(w!("user32.dll")) {
        if let Some(proc) = GetProcAddress(user32, windows::core::s!("SetWindowCompositionAttribute"))
        {
            if let Ok(orig) = MinHook::create_hook(proc as *mut c_void, set_wca_hook as *mut c_void)
            {
                ORIG_SET_WCA.store(orig as usize, Ordering::Release);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_detect_taskbar_edge_all_four_sides_and_negative_monitor() {
        let primary = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        assert_eq!(
            detect_taskbar_edge(
                RECT {
                    left: 0,
                    top: 1040,
                    right: 1920,
                    bottom: 1080
                },
                primary
            ),
            HighlightEdge::Top
        );
        assert_eq!(
            detect_taskbar_edge(
                RECT {
                    left: 0,
                    top: 0,
                    right: 1920,
                    bottom: 40
                },
                primary
            ),
            HighlightEdge::Bottom
        );
        assert_eq!(
            detect_taskbar_edge(
                RECT {
                    left: 0,
                    top: 0,
                    right: 60,
                    bottom: 1080
                },
                primary
            ),
            HighlightEdge::Right
        );
        assert_eq!(
            detect_taskbar_edge(
                RECT {
                    left: 1860,
                    top: 0,
                    right: 1920,
                    bottom: 1080
                },
                primary
            ),
            HighlightEdge::Left
        );

        let left_monitor = RECT {
            left: -1920,
            top: 0,
            right: 0,
            bottom: 1080,
        };
        assert_eq!(
            detect_taskbar_edge(
                RECT {
                    left: -1920,
                    top: 1040,
                    right: 0,
                    bottom: 1080
                },
                left_monitor
            ),
            HighlightEdge::Top
        );
    }

    #[test]
    fn movement_coalesces_per_monitor_without_dropping_state_changes() {
        let mut pending = HashMap::new();
        assert!(queue_refresh(&mut pending, 1, Refresh::Geometry));
        assert!(!queue_refresh(&mut pending, 1, Refresh::Geometry));
        assert!(queue_refresh(&mut pending, 2, Refresh::Geometry));
        assert!(!queue_refresh(&mut pending, 1, Refresh::State));
        assert!(!queue_refresh(&mut pending, 1, Refresh::Geometry));
        assert_eq!(pending.remove(&1), Some(Refresh::State));
        assert_eq!(pending.remove(&2), Some(Refresh::Geometry));
        assert!(queue_refresh(&mut pending, 1, Refresh::Geometry));
    }

    #[test]
    fn test_start_or_search_exe_and_state_priority() {
        assert!(is_start_or_search_exe("StartMenuExperienceHost.exe"));
        assert!(is_start_or_search_exe("searchapp.exe"));
        assert!(is_start_or_search_exe("SearchUI.exe"));
        assert!(!is_start_or_search_exe("explorer.exe"));

        assert_eq!(
            classify_taskbar_state(true, true, true),
            TaskbarVisualState::StartOrSearch
        );
        assert_eq!(
            classify_taskbar_state(false, true, true),
            TaskbarVisualState::Maximized
        );
        assert_eq!(
            classify_taskbar_state(false, false, true),
            TaskbarVisualState::Normal
        );
        assert_eq!(
            classify_taskbar_state(false, false, false),
            TaskbarVisualState::Desktop
        );
    }
}
