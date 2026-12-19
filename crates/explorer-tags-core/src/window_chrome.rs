use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::sync::{Mutex, OnceLock};
use windows::core::s;
use windows::Win32::Foundation::{BOOL, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmExtendFrameIntoClientArea, DwmSetWindowAttribute, DWMWA_SYSTEMBACKDROP_TYPE,
    DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress, LoadLibraryA};
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, ReleaseCapture, VK_LBUTTON};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetCursorPos, GetWindowLongPtrW, GetWindowRect, GetWindowTextLengthW,
    GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible, IsZoomed, SendMessageW,
    SetWindowLongPtrW, SetWindowPos, ShowWindow, GWL_STYLE, HTBOTTOM, HTBOTTOMLEFT,
    HTBOTTOMRIGHT, HTCAPTION, HTLEFT, HTRIGHT, HTTOP, HTTOPLEFT, HTTOPRIGHT, SWP_FRAMECHANGED,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SW_MAXIMIZE, SW_MINIMIZE, SW_RESTORE,
    WM_NCACTIVATE, WM_NCCALCSIZE, WM_NCDESTROY, WM_NCLBUTTONDOWN, WM_NCPAINT, WS_BORDER,
    WS_CAPTION, WS_DLGFRAME, WS_MAXIMIZEBOX, WS_MINIMIZEBOX, WS_POPUP, WS_SYSMENU, WS_THICKFRAME,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
pub enum ResizeEdge {
    Left = HTLEFT as usize,
    Right = HTRIGHT as usize,
    Top = HTTOP as usize,
    TopLeft = HTTOPLEFT as usize,
    TopRight = HTTOPRIGHT as usize,
    Bottom = HTBOTTOM as usize,
    BottomLeft = HTBOTTOMLEFT as usize,
    BottomRight = HTBOTTOMRIGHT as usize,
}

impl ResizeEdge {
    pub fn from_index(code: i32) -> Option<Self> {
        match code as u32 {
            HTLEFT => Some(Self::Left),
            HTRIGHT => Some(Self::Right),
            HTTOP => Some(Self::Top),
            HTTOPLEFT => Some(Self::TopLeft),
            HTTOPRIGHT => Some(Self::TopRight),
            HTBOTTOM => Some(Self::Bottom),
            HTBOTTOMLEFT => Some(Self::BottomLeft),
            HTBOTTOMRIGHT => Some(Self::BottomRight),
            _ => None,
        }
    }
}

#[derive(Clone, Copy)]
enum ActiveSessionKind {
    Drag,
    Resize {
        edge: ResizeEdge,
        min_w: i32,
        min_h: i32,
    },
}

#[derive(Clone, Copy)]
struct DragResizeSession {
    hwnd_raw: isize,
    start_cursor: POINT,
    start_rect: RECT,
    kind: ActiveSessionKind,
}

const STUDIO_CHROME_SUBCLASS_ID: usize = 0x4556_4348;

static ACTIVE_SESSION: OnceLock<Mutex<Option<DragResizeSession>>> = OnceLock::new();
static RESTORE_RECTS: OnceLock<Mutex<HashMap<isize, RECT>>> = OnceLock::new();
static SUBCLASSED_CHROME_HWNDS: OnceLock<Mutex<HashSet<isize>>> = OnceLock::new();

fn session_lock() -> &'static Mutex<Option<DragResizeSession>> {
    ACTIVE_SESSION.get_or_init(|| Mutex::new(None))
}

fn restore_rects_lock() -> &'static Mutex<HashMap<isize, RECT>> {
    RESTORE_RECTS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn subclassed_chrome_lock() -> &'static Mutex<HashSet<isize>> {
    SUBCLASSED_CHROME_HWNDS.get_or_init(|| Mutex::new(HashSet::new()))
}

unsafe extern "system" fn studio_chrome_subclass_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _uid_subclass: usize,
    _dw_ref_data: usize,
) -> LRESULT {
    match msg {
        WM_NCCALCSIZE if wparam.0 != 0 => return LRESULT(0),
        WM_NCPAINT => return LRESULT(0),
        WM_NCACTIVATE => {
            // SAFETY: Passing `LPARAM(-1)` tells Win32 to skip classic non-client caption repainting.
            return unsafe { DefSubclassProc(hwnd, msg, wparam, LPARAM(-1)) };
        }
        WM_NCDESTROY => {
            let key = hwnd.0 as isize;
            if let Ok(mut set) = subclassed_chrome_lock().lock() {
                set.remove(&key);
            }
            if let Ok(mut rects) = restore_rects_lock().lock() {
                rects.remove(&key);
            }
            // SAFETY: Removing our subclass on window destruction before chaining to `DefSubclassProc`.
            unsafe {
                let _ = RemoveWindowSubclass(
                    hwnd,
                    Some(studio_chrome_subclass_proc),
                    STUDIO_CHROME_SUBCLASS_ID,
                );
            }
        }
        _ => {}
    }
    // SAFETY: Forwarding unhandled messages to the previous window subclass/procedure.
    unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
}

struct FindOwnWindowState {
    pid: u32,
    target_title: String,
    found: Option<HWND>,
}

unsafe extern "system" fn enum_own_window_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    // SAFETY: `lparam` points to a valid stack-allocated `FindOwnWindowState` for the duration of `EnumWindows`.
    let state = unsafe { &mut *(lparam.0 as *mut FindOwnWindowState) };
    let mut win_pid: u32 = 0;
    // SAFETY: `hwnd` is a valid top-level window handle provided by `EnumWindows`.
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut win_pid));
    }
    if win_pid != state.pid {
        return BOOL(1);
    }

    // SAFETY: `hwnd` belongs to the current process; querying title length is safe.
    let len = unsafe { GetWindowTextLengthW(hwnd) };
    if len <= 0 {
        return BOOL(1);
    }

    let mut buf = vec![0u16; (len as usize) + 1];
    // SAFETY: `buf` has capacity for `len + 1` UTF-16 code units.
    let copied = unsafe { GetWindowTextW(hwnd, &mut buf) };
    if copied > 0 {
        let title = String::from_utf16_lossy(&buf[..copied as usize]);
        if title == state.target_title {
            state.found = Some(hwnd);
            return BOOL(0);
        }
    }

    BOOL(1)
}

/// Находит окно текущего процесса по точному заголовку.
pub fn find_own_window_by_title(title: &str) -> Option<HWND> {
    // SAFETY: `GetCurrentProcessId` has no preconditions.
    let pid = unsafe { GetCurrentProcessId() };
    let mut state = FindOwnWindowState {
        pid,
        target_title: title.to_string(),
        found: None,
    };
    let lparam = LPARAM(&mut state as *mut FindOwnWindowState as isize);
    // SAFETY: `enum_own_window_proc` and `state` remain valid for the synchronous `EnumWindows` call.
    unsafe {
        let _ = EnumWindows(Some(enum_own_window_proc), lparam);
    }
    state.found
}

struct FindOwnVisibleState {
    pid: u32,
    found: Option<HWND>,
}

unsafe extern "system" fn enum_own_visible_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    // SAFETY: `lparam` points to a valid stack-allocated `FindOwnVisibleState` for `EnumWindows`.
    let state = unsafe { &mut *(lparam.0 as *mut FindOwnVisibleState) };
    let mut win_pid: u32 = 0;
    // SAFETY: `hwnd` is a valid top-level window handle provided by `EnumWindows`.
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut win_pid));
    }
    if win_pid != state.pid {
        return BOOL(1);
    }
    // SAFETY: `IsWindowVisible` is safe for any valid `hwnd`.
    if unsafe { IsWindowVisible(hwnd).as_bool() } {
        state.found = Some(hwnd);
        return BOOL(0);
    }
    BOOL(1)
}

/// Находит любое видимое окно текущего процесса (резервный поиск).
pub fn find_own_visible_window() -> Option<HWND> {
    // SAFETY: `GetCurrentProcessId` has no preconditions.
    let pid = unsafe { GetCurrentProcessId() };
    let mut state = FindOwnVisibleState { pid, found: None };
    let lparam = LPARAM(&mut state as *mut FindOwnVisibleState as isize);
    // SAFETY: `enum_own_visible_proc` and `state` remain valid for the synchronous `EnumWindows` call.
    unsafe {
        let _ = EnumWindows(Some(enum_own_visible_proc), lparam);
    }
    state.found
}

/// Проверяет, нажата ли левая кнопка мыши в данный момент.
pub fn is_left_mouse_button_down() -> bool {
    // SAFETY: `GetAsyncKeyState` is a stateless Win32 key-state query.
    unsafe { (GetAsyncKeyState(VK_LBUTTON.0 as i32) as u16 & 0x8000) != 0 }
}

/// Возвращает `true`, если активна сессия перетаскивания или ресайза.
pub fn is_drag_resize_session_active() -> bool {
    session_lock()
        .lock()
        .ok()
        .and_then(|g| *g)
        .is_some()
}

#[repr(C)]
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

type SetWindowCompositionAttributeFn =
    unsafe extern "system" fn(HWND, *mut WindowCompositionAttribData) -> BOOL;

fn try_win10_acrylic_fallback(hwnd: HWND, is_dark: bool) {
    // SAFETY: `GetModuleHandleA` / `LoadLibraryA` for `user32.dll` and `GetProcAddress` for `SetWindowCompositionAttribute` are standard Win32 lookups.
    let proc_addr = unsafe {
        let hmod = GetModuleHandleA(s!("user32.dll")).or_else(|_| LoadLibraryA(s!("user32.dll")));
        match hmod {
            Ok(m) => GetProcAddress(m, s!("SetWindowCompositionAttribute")),
            Err(_) => None,
        }
    };
    let Some(func) = proc_addr else {
        return;
    };
    // SAFETY: `SetWindowCompositionAttribute` has the exact `fn(HWND, *mut WindowCompositionAttribData) -> BOOL` ABI on Windows 10/11.
    let set_wca: SetWindowCompositionAttributeFn = unsafe { std::mem::transmute(func) };

    let tint_abgr: u32 = if is_dark { 0xCC12_0D0D } else { 0xD8FA_F6F5 };
    let mut policy = AccentPolicy {
        accent_state: 4, // ACCENT_ENABLE_ACRYLICBLURBEHIND
        accent_flags: 2,
        gradient_color: tint_abgr,
        animation_id: 0,
    };
    let mut data = WindowCompositionAttribData {
        attrib: 19, // WCA_ACCENT_POLICY
        pv_data: (&mut policy as *mut AccentPolicy).cast::<c_void>(),
        cb_data: std::mem::size_of::<AccentPolicy>(),
    };
    // SAFETY: `hwnd` is a valid window handle and `data` points to `policy` for the duration of the call.
    unsafe {
        let _ = set_wca(hwnd, &mut data);
    }
}

/// Убирает остаточные системные стили заголовка/кнопок и применяет DWM-хромировку Optical Studio.
pub fn apply_studio_window_chrome(hwnd: HWND, is_dark: bool, enable_backdrop: bool) {
    if hwnd.0.is_null() {
        return;
    }

    let key = hwnd.0 as isize;
    let needs_subclass = subclassed_chrome_lock()
        .lock()
        .ok()
        .map(|s| !s.contains(&key))
        .unwrap_or(false);
    if needs_subclass {
        // SAFETY: Installing subclass on our own top-level HWND to suppress non-client Win98 caption painting.
        let installed = unsafe {
            SetWindowSubclass(
                hwnd,
                Some(studio_chrome_subclass_proc),
                STUDIO_CHROME_SUBCLASS_ID,
                0,
            )
            .as_bool()
        };
        if installed {
            if let Ok(mut set) = subclassed_chrome_lock().lock() {
                set.insert(key);
            }
        }
    }

    // Убираем системные стили заголовка/рамки и переводим окно в чистый WS_POPUP,
    // чтобы Windows никогда не рисовала классическую неклиентскую шапку поверх DWM/Slint.
    // SAFETY: `hwnd` is non-null; clearing caption/border/sysmenu/box/thickframe flags and setting `WS_POPUP` prevents native caption painting.
    unsafe {
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
        let strip_mask = (WS_CAPTION.0
            | WS_SYSMENU.0
            | WS_MINIMIZEBOX.0
            | WS_MAXIMIZEBOX.0
            | WS_THICKFRAME.0
            | WS_BORDER.0
            | WS_DLGFRAME.0) as isize;
        let clean_style = (style & !strip_mask) | (WS_POPUP.0 as isize);
        if clean_style != style {
            let _ = SetWindowLongPtrW(hwnd, GWL_STYLE, clean_style);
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

    let dark: i32 = if is_dark { 1 } else { 0 };
    // SAFETY: `hwnd` is non-null and `dark` is a 4-byte `i32` matching `DWMWA_USE_IMMERSIVE_DARK_MODE`.
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&dark as *const i32).cast::<c_void>(),
            std::mem::size_of::<i32>() as u32,
        );
    }

    let corner: i32 = DWMWCP_ROUND.0;
    // SAFETY: `hwnd` is non-null and `corner` is a 4-byte `i32` matching `DWMWA_WINDOW_CORNER_PREFERENCE`.
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&corner as *const i32).cast::<c_void>(),
            std::mem::size_of::<i32>() as u32,
        );
    }

    if enable_backdrop {
        let margins = MARGINS {
            cxLeftWidth: -1,
            cxRightWidth: -1,
            cyTopHeight: -1,
            cyBottomHeight: -1,
        };
        // SAFETY: `hwnd` is non-null and `margins` is a valid `MARGINS` struct.
        unsafe {
            let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);
        }

        // DWMSBT_TRANSIENTWINDOW = 3 (Acrylic on Windows 11 22H2+)
        let backdrop_type: i32 = 3;
        // SAFETY: `hwnd` is non-null and `backdrop_type` is a 4-byte `i32` matching `DWMWA_SYSTEMBACKDROP_TYPE`.
        let win11_ok = unsafe {
            DwmSetWindowAttribute(
                hwnd,
                DWMWA_SYSTEMBACKDROP_TYPE,
                (&backdrop_type as *const i32).cast::<c_void>(),
                std::mem::size_of::<i32>() as u32,
            )
            .is_ok()
        };

        if !win11_ok {
            try_win10_acrylic_fallback(hwnd, is_dark);
        }
    }
}

/// Начинает плавное перетаскивание безрамочного окна по экранным координатам курсора.
pub fn start_window_drag_session(hwnd: HWND) {
    if hwnd.0.is_null() {
        return;
    }

    let mut cursor = POINT::default();
    // SAFETY: `GetCursorPos` writes to a valid stack `POINT`.
    let got_cursor = unsafe { GetCursorPos(&mut cursor).is_ok() };
    if !got_cursor {
        return;
    }

    if let Some(saved) = restore_rects_lock()
        .lock()
        .ok()
        .and_then(|mut g| g.remove(&(hwnd.0 as isize)))
    {
        let w = (saved.right - saved.left).max(400);
        let h = (saved.bottom - saved.top).max(300);
        let new_x = cursor.x - (w / 2);
        let new_y = (cursor.y - 20).max(saved.top.min(cursor.y - 20));
        // SAFETY: `hwnd` is non-null; restoring pre-maximize bounds before starting drag.
        unsafe {
            let _ = SetWindowPos(hwnd, None, new_x, new_y, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
        }
    } else if is_window_maximized(hwnd) {
        // SAFETY: `hwnd` is a valid non-null window handle; restore before dragging.
        unsafe {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
    }

    let mut rect = RECT::default();
    // SAFETY: `GetWindowRect` writes to a valid stack `RECT` for non-null `hwnd`.
    if unsafe { GetWindowRect(hwnd, &mut rect).is_err() } {
        return;
    }

    if let Ok(mut guard) = session_lock().lock() {
        *guard = Some(DragResizeSession {
            hwnd_raw: hwnd.0 as isize,
            start_cursor: cursor,
            start_rect: rect,
            kind: ActiveSessionKind::Drag,
        });
    }
}

/// Обновляет позицию окна в процессе перетаскивания (или размер в процессе ресайза).
pub fn update_window_drag_session() {
    if !is_left_mouse_button_down() {
        end_window_drag_resize_session();
        return;
    }
    let Some(session) = session_lock().lock().ok().and_then(|g| *g) else {
        return;
    };
    let hwnd = HWND(session.hwnd_raw as *mut c_void);
    if hwnd.0.is_null() {
        return;
    }

    let mut cursor = POINT::default();
    // SAFETY: `GetCursorPos` writes to a valid stack `POINT`.
    if unsafe { GetCursorPos(&mut cursor).is_err() } {
        return;
    }

    let dx = cursor.x - session.start_cursor.x;
    let dy = cursor.y - session.start_cursor.y;

    match session.kind {
        ActiveSessionKind::Drag => {
            let new_x = session.start_rect.left + dx;
            let new_y = session.start_rect.top + dy;
            // SAFETY: `hwnd` is non-null; `SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE` moves the window cleanly.
            unsafe {
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    new_x,
                    new_y,
                    0,
                    0,
                    SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
        }
        ActiveSessionKind::Resize { edge, min_w, min_h } => {
            let mut left = session.start_rect.left;
            let mut top = session.start_rect.top;
            let mut right = session.start_rect.right;
            let mut bottom = session.start_rect.bottom;

            match edge {
                ResizeEdge::Left | ResizeEdge::TopLeft | ResizeEdge::BottomLeft => {
                    left = (session.start_rect.left + dx).min(right - min_w);
                }
                ResizeEdge::Right | ResizeEdge::TopRight | ResizeEdge::BottomRight => {
                    right = (session.start_rect.right + dx).max(left + min_w);
                }
                _ => {}
            }

            match edge {
                ResizeEdge::Top | ResizeEdge::TopLeft | ResizeEdge::TopRight => {
                    top = (session.start_rect.top + dy).min(bottom - min_h);
                }
                ResizeEdge::Bottom | ResizeEdge::BottomLeft | ResizeEdge::BottomRight => {
                    bottom = (session.start_rect.bottom + dy).max(top + min_h);
                }
                _ => {}
            }

            let w = (right - left).max(min_w);
            let h = (bottom - top).max(min_h);
            // SAFETY: `hwnd` is non-null; `SetWindowPos` updates window bounds without altering Z-order.
            unsafe {
                let _ = SetWindowPos(hwnd, None, left, top, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
            }
        }
    }
}

/// Начинает плавный ресайз безрамочного окна по экранным координатам курсора.
pub fn start_window_resize_session(hwnd: HWND, edge: ResizeEdge, min_logical_w: i32, min_logical_h: i32) {
    if hwnd.0.is_null() {
        return;
    }

    let mut cursor = POINT::default();
    // SAFETY: `GetCursorPos` writes to a valid stack `POINT`.
    if unsafe { GetCursorPos(&mut cursor).is_err() } {
        return;
    }

    let mut rect = RECT::default();
    // SAFETY: `GetWindowRect` writes to a valid stack `RECT` for non-null `hwnd`.
    if unsafe { GetWindowRect(hwnd, &mut rect).is_err() } {
        return;
    }

    // SAFETY: `GetDpiForWindow` returns the DPI for a valid `hwnd` (or 0 on fallback).
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    let scale = if dpi > 0 { dpi as f32 / 96.0 } else { 1.0 };
    let min_w = ((min_logical_w as f32) * scale).round() as i32;
    let min_h = ((min_logical_h as f32) * scale).round() as i32;

    if let Ok(mut guard) = session_lock().lock() {
        *guard = Some(DragResizeSession {
            hwnd_raw: hwnd.0 as isize,
            start_cursor: cursor,
            start_rect: rect,
            kind: ActiveSessionKind::Resize {
                edge,
                min_w: min_w.max(320),
                min_h: min_h.max(240),
            },
        });
    }
}

/// Обновляет размер окна в процессе ресайза.
pub fn update_window_resize_session() {
    update_window_drag_session();
}

/// Завершает текущую сессию перетаскивания или ресайза.
pub fn end_window_drag_resize_session() {
    if let Ok(mut guard) = session_lock().lock() {
        *guard = None;
    }
}

/// Запускает нативное перетаскивание безрамочного окна (сохраняет Aero Snap).
pub fn begin_window_drag(hwnd: HWND) {
    if hwnd.0.is_null() {
        return;
    }
    // SAFETY: `ReleaseCapture` + `SendMessageW(WM_NCLBUTTONDOWN, HTCAPTION)` is the standard Win32 frameless drag pattern.
    unsafe {
        let _ = ReleaseCapture();
        let _ = SendMessageW(hwnd, WM_NCLBUTTONDOWN, WPARAM(HTCAPTION as usize), LPARAM(0));
    }
}

/// Запускает нативный ресайз безрамочного окна за указанную грань/угол.
pub fn begin_window_resize(hwnd: HWND, edge: ResizeEdge) {
    if hwnd.0.is_null() {
        return;
    }
    // SAFETY: `ReleaseCapture` + `SendMessageW(WM_NCLBUTTONDOWN, HT*)` is the standard Win32 frameless resize pattern.
    unsafe {
        let _ = ReleaseCapture();
        let _ = SendMessageW(hwnd, WM_NCLBUTTONDOWN, WPARAM(edge as usize), LPARAM(0));
    }
}

/// Сворачивает окно.
pub fn minimize_window(hwnd: HWND) {
    if hwnd.0.is_null() {
        return;
    }
    // SAFETY: `hwnd` is a valid non-null window handle.
    unsafe {
        let _ = ShowWindow(hwnd, SW_MINIMIZE);
    }
}

/// Проверяет, развёрнуто ли окно на весь экран (или на рабочую область монитора).
pub fn is_window_maximized(hwnd: HWND) -> bool {
    if hwnd.0.is_null() {
        return false;
    }
    if restore_rects_lock()
        .lock()
        .ok()
        .map(|g| g.contains_key(&(hwnd.0 as isize)))
        .unwrap_or(false)
    {
        return true;
    }
    // SAFETY: `hwnd` is a valid non-null window handle.
    unsafe { IsZoomed(hwnd).as_bool() }
}

/// Переключает состояние разворота безрамочного окна по рабочей области монитора и возвращает новое состояние (`true` = развёрнуто).
pub fn toggle_maximize_window(hwnd: HWND) -> bool {
    if hwnd.0.is_null() {
        return false;
    }

    let key = hwnd.0 as isize;
    if let Some(saved) = restore_rects_lock()
        .lock()
        .ok()
        .and_then(|mut g| g.remove(&key))
    {
        let w = (saved.right - saved.left).max(320);
        let h = (saved.bottom - saved.top).max(240);
        // SAFETY: `hwnd` is a valid non-null window handle; restoring saved bounds.
        unsafe {
            let _ = SetWindowPos(
                hwnd,
                None,
                saved.left,
                saved.top,
                w,
                h,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
        return false;
    }

    // SAFETY: `hwnd` is a valid non-null window handle.
    let style = unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) };
    if (style & (WS_POPUP.0 as isize)) != 0 {
        let mut current = RECT::default();
        // SAFETY: `GetWindowRect` writes to a valid stack `RECT` for non-null `hwnd`.
        if unsafe { GetWindowRect(hwnd, &mut current).is_ok() } {
            // SAFETY: `MonitorFromWindow` returns a valid HMONITOR for any valid `hwnd`.
            let hmon = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
            let mut mi = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            // SAFETY: `mi.cbSize` is initialized and `hmon` is valid from `MonitorFromWindow`.
            if unsafe { GetMonitorInfoW(hmon, &mut mi).as_bool() } {
                let work = mi.rcWork;
                let work_w = (work.right - work.left).max(320);
                let work_h = (work.bottom - work.top).max(240);
                if let Ok(mut guard) = restore_rects_lock().lock() {
                    guard.insert(key, current);
                }
                // SAFETY: `hwnd` is non-null; snapping borderless window to monitor work area.
                unsafe {
                    let _ = SetWindowPos(
                        hwnd,
                        None,
                        work.left,
                        work.top,
                        work_w,
                        work_h,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
                return true;
            }
        }
    }

    // SAFETY: `hwnd` is a valid non-null window handle.
    let was_zoomed = unsafe { IsZoomed(hwnd).as_bool() };
    // SAFETY: `hwnd` is a valid non-null window handle.
    unsafe {
        let _ = ShowWindow(hwnd, if was_zoomed { SW_RESTORE } else { SW_MAXIMIZE });
    }
    !was_zoomed
}
