use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, AtomicU64, Ordering};
use std::sync::{mpsc, Mutex, OnceLock};
use std::time::Instant;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::System::Threading::{GetCurrentProcessId, GetCurrentThreadId};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VK_CONTROL, VK_ESCAPE, VK_MENU, VK_SHIFT, VK_SPACE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetAncestor, GetClassNameW, GetForegroundWindow,
    GetGUIThreadInfo, GetMessageW, GetWindowThreadProcessId, PostThreadMessageW,
    SetForegroundWindow, SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx, GA_ROOT,
    GA_ROOTOWNER, GUITHREADINFO, HHOOK, KBDLLHOOKSTRUCT, MSG, WH_KEYBOARD_LL, WM_KEYDOWN,
    WM_KEYUP, WM_QUIT, WM_SYSKEYDOWN,
};

use crate::explorer_fx;

use super::preview_host::preview_host_hwnd;
use super::selection::{get_explorer_selected_path, is_explorer_window};
use super::webview_host::webview_host_hwnd;

static HOOK_HANDLE: AtomicIsize = AtomicIsize::new(0);
static HOOK_THREAD_ID: AtomicU32 = AtomicU32::new(0);
static QUICKLOOK_ENABLED: AtomicBool = AtomicBool::new(true);
static IS_QUICKLOOK_OPEN: AtomicBool = AtomicBool::new(false);
static QUICKLOOK_HWND_KBD: AtomicIsize = AtomicIsize::new(0);
static LAST_EXPLORER_HWND: AtomicIsize = AtomicIsize::new(0);
static CURRENT_PATH: Mutex<Option<std::path::PathBuf>> = Mutex::new(None);
static NAV_GEN: AtomicU64 = AtomicU64::new(0);
static HOOK_EPOCH: OnceLock<Instant> = OnceLock::new();
static LAST_SPACE_CLOSE_MS: AtomicU64 = AtomicU64::new(0);

fn elapsed_ms() -> u64 {
    HOOK_EPOCH.get_or_init(Instant::now).elapsed().as_millis() as u64
}

type TriggerCallback = Box<dyn Fn(std::path::PathBuf) + Send + Sync + 'static>;
static ON_TRIGGER: Mutex<Option<TriggerCallback>> = Mutex::new(None);

type CloseCallback = Box<dyn Fn() + Send + Sync + 'static>;
static ON_CLOSE: Mutex<Option<CloseCallback>> = Mutex::new(None);

type FxHotkeyCallback = Box<dyn Fn() + Send + Sync + 'static>;
static ON_FX_HOTKEY: Mutex<Option<FxHotkeyCallback>> = Mutex::new(None);
static ON_GLASS_KILL_HOTKEY: Mutex<Option<FxHotkeyCallback>> = Mutex::new(None);

enum SelectionCmd {
    ToggleSpace,
    NavigateArrow { gen: u64 },
    Close,
}

static SELECTION_TX: OnceLock<mpsc::Sender<SelectionCmd>> = OnceLock::new();

fn selection_worker() -> &'static mpsc::Sender<SelectionCmd> {
    SELECTION_TX.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<SelectionCmd>();
        std::thread::Builder::new()
            .name("ExplorerTags-SelectionWorker".to_string())
            .spawn(move || {
                // SAFETY: Однократная инициализация STA COM на постоянном рабочем потоке.
                unsafe {
                    let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
                }

                while let Ok(cmd) = rx.recv() {
                    match cmd {
                        SelectionCmd::ToggleSpace => {
                            handle_space_toggle();
                        }
                        SelectionCmd::NavigateArrow { gen } => {
                            std::thread::sleep(std::time::Duration::from_millis(20));
                            if NAV_GEN.load(Ordering::SeqCst) != gen {
                                continue;
                            }
                            if let Some(selected_path) = get_explorer_selected_path() {
                                let mut curr = CURRENT_PATH.lock().unwrap();
                                if curr.as_ref() != Some(&selected_path) {
                                    *curr = Some(selected_path.clone());
                                    drop(curr);
                                    if let Ok(lock) = ON_TRIGGER.lock() {
                                        if let Some(cb) = lock.as_ref() {
                                            cb(selected_path);
                                        }
                                    }
                                }
                            }
                        }
                        SelectionCmd::Close => {
                            if let Ok(lock) = ON_CLOSE.lock() {
                                if let Some(cb) = lock.as_ref() {
                                    cb();
                                }
                            }
                        }
                    }
                }

                // SAFETY: Парное завершение STA COM при закрытии канала.
                unsafe {
                    CoUninitialize();
                }
            })
            .ok();
        tx
    })
}

fn handle_space_toggle() {
    if let Some(selected_path) = get_explorer_selected_path() {
        let curr = CURRENT_PATH.lock().unwrap().clone();
        if is_quicklook_open() && curr.as_ref() == Some(&selected_path) {
            set_quicklook_open(false);
            if let Ok(lock) = ON_CLOSE.lock() {
                if let Some(cb) = lock.as_ref() {
                    cb();
                }
            }
        } else {
            set_quicklook_open(true);
            *CURRENT_PATH.lock().unwrap() = Some(selected_path.clone());
            if let Ok(lock) = ON_TRIGGER.lock() {
                if let Some(cb) = lock.as_ref() {
                    cb(selected_path);
                }
            }
        }
    } else if is_quicklook_open() {
        set_quicklook_open(false);
        if let Ok(lock) = ON_CLOSE.lock() {
            if let Some(cb) = lock.as_ref() {
                cb();
            }
        }
    }
}

pub fn set_quicklook_hwnd_for_kbd(hwnd: HWND) {
    QUICKLOOK_HWND_KBD.store(hwnd.0 as isize, Ordering::SeqCst);
}

pub fn set_last_explorer_hwnd(hwnd: HWND) {
    if !hwnd.0.is_null() {
        LAST_EXPLORER_HWND.store(hwnd.0 as isize, Ordering::SeqCst);
    }
}

pub fn get_last_explorer_hwnd() -> HWND {
    HWND(LAST_EXPLORER_HWND.load(Ordering::Acquire) as *mut _)
}

pub fn set_quicklook_enabled(enabled: bool) {
    QUICKLOOK_ENABLED.store(enabled, Ordering::SeqCst);
}

pub fn is_quicklook_enabled() -> bool {
    QUICKLOOK_ENABLED.load(Ordering::SeqCst)
}

pub fn set_quicklook_open(open: bool) {
    IS_QUICKLOOK_OPEN.store(open, Ordering::SeqCst);
    if !open {
        if let Ok(mut lock) = CURRENT_PATH.lock() {
            *lock = None;
        }
    }
}

pub fn is_quicklook_open() -> bool {
    IS_QUICKLOOK_OPEN.load(Ordering::SeqCst)
}

pub fn set_on_trigger<F>(callback: F)
where
    F: Fn(std::path::PathBuf) + Send + Sync + 'static,
{
    let mut lock = ON_TRIGGER.lock().unwrap();
    *lock = Some(Box::new(callback));
}

pub fn set_on_close<F>(callback: F)
where
    F: Fn() + Send + Sync + 'static,
{
    let mut lock = ON_CLOSE.lock().unwrap();
    *lock = Some(Box::new(callback));
}

pub fn set_on_fx_hotkey<F>(callback: F)
where
    F: Fn() + Send + Sync + 'static,
{
    let mut lock = ON_FX_HOTKEY.lock().unwrap();
    *lock = Some(Box::new(callback));
}

pub fn set_on_glass_kill_hotkey<F>(callback: F)
where
    F: Fn() + Send + Sync + 'static,
{
    let mut lock = ON_GLASS_KILL_HOTKEY.lock().unwrap();
    *lock = Some(Box::new(callback));
}

pub fn start_keyboard_hook() -> Result<(), String> {
    // Заранее прогреваем постоянный STA-поток выбора, чтобы первое нажатие Space было мгновенным
    let _ = selection_worker();

    if HOOK_THREAD_ID.load(Ordering::Acquire) != 0 {
        return Ok(());
    }

    let (tx, rx) = mpsc::sync_channel::<Result<(), String>>(1);
    std::thread::Builder::new()
        .name("ExplorerTags-KeyboardHook".to_string())
        .spawn(move || {
            // SAFETY: Установка глобального WH_KEYBOARD_LL хука на выделенном Win32-потоке
            // с собственным циклом сообщений (без привязки очереди ввода к winit / дочерним HWND).
            let hook = match unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(ll_keyboard_proc), None, 0) } {
                Ok(h) => h,
                Err(e) => {
                    let _ = tx.send(Err(e.to_string()));
                    return;
                }
            };

            // SAFETY: `GetCurrentThreadId` не имеет предусловий.
            let tid = unsafe { GetCurrentThreadId() };
            HOOK_HANDLE.store(hook.0 as isize, Ordering::SeqCst);
            HOOK_THREAD_ID.store(tid, Ordering::SeqCst);
            let _ = tx.send(Ok(()));

            let mut msg = MSG::default();
            loop {
                // SAFETY: Стандартный цикл выборки сообщений выделенного Win32-потока хука.
                let ret = unsafe { GetMessageW(&mut msg, None, 0, 0) };
                if ret.0 <= 0 {
                    break;
                }
                // SAFETY: `msg` получен от `GetMessageW`.
                unsafe {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }

            HOOK_THREAD_ID.store(0, Ordering::SeqCst);
            let prev = HOOK_HANDLE.swap(0, Ordering::SeqCst);
            if prev != 0 {
                // SAFETY: `prev` — валидный HHOOK, установленный на этом потоке.
                unsafe {
                    let _ = UnhookWindowsHookEx(HHOOK(prev as *mut _));
                }
            }
        })
        .map_err(|e| e.to_string())?;

    rx.recv()
        .map_err(|e| format!("Keyboard hook thread exited unexpectedly: {e}"))?
}

pub fn stop_keyboard_hook() {
    let tid = HOOK_THREAD_ID.swap(0, Ordering::SeqCst);
    if tid != 0 {
        // SAFETY: `tid` — действующий Win32 thread ID выделенного потока хука.
        unsafe {
            let _ = PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0));
        }
    }
    let prev = HOOK_HANDLE.swap(0, Ordering::SeqCst);
    if prev != 0 {
        // SAFETY: `prev` — валидный HHOOK, полученный из `SetWindowsHookExW`.
        unsafe {
            let _ = UnhookWindowsHookEx(HHOOK(prev as *mut _));
        }
    }
}

fn is_hwnd_or_root_or_owner_equal(fg: HWND, target: HWND) -> bool {
    if fg.0.is_null() || target.0.is_null() {
        return false;
    }
    if fg == target {
        return true;
    }
    // SAFETY: GetAncestor is safe for any HWND and resolves both child trees and owned popups.
    unsafe { GetAncestor(fg, GA_ROOT) == target || GetAncestor(fg, GA_ROOTOWNER) == target }
}

pub fn is_our_quicklook_window(fg: HWND) -> bool {
    if fg.0.is_null() {
        return false;
    }
    let mut pid = 0u32;
    // SAFETY: Query owning PID of foreground window.
    unsafe {
        GetWindowThreadProcessId(fg, Some(&mut pid));
        if pid != 0 && pid == GetCurrentProcessId() {
            return true;
        }
    }
    let ql_hwnd = HWND(QUICKLOOK_HWND_KBD.load(Ordering::Acquire) as *mut _);
    is_hwnd_or_root_or_owner_equal(fg, ql_hwnd)
        || is_hwnd_or_root_or_owner_equal(fg, preview_host_hwnd())
        || is_hwnd_or_root_or_owner_equal(fg, webview_host_hwnd())
}

pub fn trigger_quicklook_close_from_window() {
    if !IS_QUICKLOOK_OPEN.swap(false, Ordering::SeqCst) {
        return;
    }
    LAST_SPACE_CLOSE_MS.store(elapsed_ms(), Ordering::Release);
    if let Ok(mut lock) = CURRENT_PATH.lock() {
        *lock = None;
    }
    let _ = selection_worker().send(SelectionCmd::Close);
}

unsafe extern "system" fn ll_keyboard_proc(
    ncode: i32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let msg = wparam.0 as u32;
    if ncode >= 0 && msg == WM_KEYUP && is_quicklook_enabled() {
        let kbd = *(lparam.0 as *const KBDLLHOOKSTRUCT);
        if kbd.vkCode == VK_SPACE.0 as u32 {
            let last_close = LAST_SPACE_CLOSE_MS.load(Ordering::Acquire);
            if last_close > 0 && elapsed_ms().saturating_sub(last_close) < 350 {
                return LRESULT(1);
            }
        }
    }
    if ncode >= 0 && (msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN) {
        let kbd = *(lparam.0 as *const KBDLLHOOKSTRUCT);

        let ctrl = GetAsyncKeyState(VK_CONTROL.0 as i32) < 0;
        let alt = GetAsyncKeyState(VK_MENU.0 as i32) < 0;
        let shift = GetAsyncKeyState(VK_SHIFT.0 as i32) < 0;

        // Аварийное отключение стекла: Ctrl+Alt+Shift+G (работает всегда)
        if ctrl && alt && shift && kbd.vkCode == 0x47 {
            std::thread::spawn(|| {
                if let Ok(lock) = ON_GLASS_KILL_HOTKEY.lock() {
                    if let Some(cb) = lock.as_ref() {
                        cb();
                    }
                }
            });
            return LRESULT(1);
        }

        // Глобальные горячие клавиши Вида Проводника: Ctrl+Alt+B и Ctrl+Alt+T
        if explorer_fx::is_hotkeys_enabled()
            && ctrl
            && alt
            && !shift
            && (kbd.vkCode == 0x42 || kbd.vkCode == 0x54)
        {
            let vk = kbd.vkCode;
            std::thread::spawn(move || {
                if vk == 0x42 {
                    explorer_fx::cycle_border_mode();
                } else {
                    explorer_fx::toggle_opacity();
                }
                if let Ok(lock) = ON_FX_HOTKEY.lock() {
                    if let Some(cb) = lock.as_ref() {
                        cb();
                    }
                }
            });
            return LRESULT(1);
        }

        if msg == WM_KEYDOWN && is_quicklook_enabled() {
            let ql_open = is_quicklook_open();

            if kbd.vkCode == VK_ESCAPE.0 as u32 && ql_open {
                trigger_quicklook_close_from_window();
                return LRESULT(1);
            } else if kbd.vkCode == 0x0D /* VK_RETURN */ && ql_open {
                let fg = GetForegroundWindow();
                let is_exp = !fg.0.is_null() && is_explorer_window(fg);
                let is_edit = !fg.0.is_null() && is_user_editing_text(fg);
                if is_exp && !is_edit {
                    set_quicklook_open(false);
                    if let Ok(lock) = ON_CLOSE.lock() {
                        if let Some(cb) = lock.as_ref() {
                            cb();
                        }
                    }
                }
            } else if (kbd.vkCode >= 0x25 && kbd.vkCode <= 0x28) && ql_open {
                let mut fg = GetForegroundWindow();
                let ql_hwnd = HWND(QUICKLOOK_HWND_KBD.load(Ordering::Acquire) as *mut _);
                let host_hwnd = preview_host_hwnd();
                let wv_hwnd = webview_host_hwnd();

                // Страховка: если окно QuickLook случайно получило фокус, мгновенно возвращаем его Проводнику
                if is_hwnd_or_root_or_owner_equal(fg, ql_hwnd)
                    && !is_hwnd_or_root_or_owner_equal(fg, host_hwnd)
                    && !is_hwnd_or_root_or_owner_equal(fg, wv_hwnd)
                {
                    let last_exp = HWND(LAST_EXPLORER_HWND.load(Ordering::Acquire) as *mut _);
                    if !last_exp.0.is_null() {
                        let _ = SetForegroundWindow(last_exp);
                        fg = last_exp;
                    }
                }

                let is_exp = !fg.0.is_null() && is_explorer_window(fg);
                let is_edit = !fg.0.is_null() && is_user_editing_text(fg);

                if is_exp && !is_edit {
                    set_last_explorer_hwnd(fg);
                    let gen = NAV_GEN.fetch_add(1, Ordering::SeqCst) + 1;
                    let _ = selection_worker().send(SelectionCmd::NavigateArrow { gen });
                }
            } else if kbd.vkCode == VK_SPACE.0 as u32 {
                let fg = GetForegroundWindow();

                if ql_open {
                    if is_our_quicklook_window(fg) {
                        trigger_quicklook_close_from_window();
                        return LRESULT(1);
                    }
                    let is_exp = !fg.0.is_null() && is_explorer_window(fg);
                    let is_edit = is_exp && is_user_editing_text(fg);
                    if !is_edit {
                        trigger_quicklook_close_from_window();
                        return LRESULT(1);
                    }
                } else {
                    let last_close = LAST_SPACE_CLOSE_MS.load(Ordering::Acquire);
                    if last_close > 0 && elapsed_ms().saturating_sub(last_close) < 250 {
                        return LRESULT(1);
                    }
                    let is_exp = !fg.0.is_null() && is_explorer_window(fg);
                    let is_edit = !fg.0.is_null() && is_user_editing_text(fg);

                    if is_exp && !is_edit {
                        set_last_explorer_hwnd(fg);
                        let _ = selection_worker().send(SelectionCmd::ToggleSpace);
                        return LRESULT(1);
                    }
                }
            }
        }
    }

    CallNextHookEx(None, ncode, wparam, lparam)
}

fn is_user_editing_text(fg: HWND) -> bool {
    // SAFETY: Запрос GUITHREADINFO и имени класса окна фокуса в локальный буфер.
    unsafe {
        let mut gui_info = GUITHREADINFO {
            cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };

        let thread_id =
            windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId(fg, None);
        if GetGUIThreadInfo(thread_id, &mut gui_info).is_ok() && !gui_info.hwndFocus.0.is_null() {
            let mut class_buf = [0u16; 96];
            let len = GetClassNameW(gui_info.hwndFocus, &mut class_buf);
            if len > 0 {
                let class_name = String::from_utf16_lossy(&class_buf[..len as usize]);
                if class_name.eq_ignore_ascii_case("Edit")
                    || class_name.eq_ignore_ascii_case("RichEdit")
                    || class_name.eq_ignore_ascii_case("RICHEDIT50W")
                    || class_name.eq_ignore_ascii_case("RichEditD2DPT")
                    || class_name.eq_ignore_ascii_case("ComboBox")
                    || class_name.eq_ignore_ascii_case("ComboBoxEx32")
                    || class_name.contains("InputSite")
                    || class_name.eq_ignore_ascii_case("TextBox")
                {
                    return true;
                }
            }
        }
    }
    false
}
