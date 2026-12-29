use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use explorer_tags_core::{
    atomic_write_bytes, ExplorerFxSnapshot, IoLoadProfile, NamedMutexGuard, TagsStore,
};
use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::{BOOL, COLORREF, HWND, LPARAM};
use windows::Win32::Graphics::Gdi::{RedrawWindow, RDW_ALLCHILDREN, RDW_FRAME, RDW_INVALIDATE};
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetForegroundWindow, GetWindowLongPtrW, IsWindow, IsWindowVisible,
    SetLayeredWindowAttributes, SetWindowLongPtrW, SetWindowPos, EVENT_OBJECT_DESTROY,
    EVENT_OBJECT_SHOW, EVENT_SYSTEM_FOREGROUND, GWL_EXSTYLE, GWL_STYLE, HWND_NOTOPMOST,
    HWND_TOPMOST, LWA_ALPHA, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER,
    SWP_NOSIZE, SWP_NOZORDER, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WS_BORDER,
    WS_CAPTION, WS_EX_LAYERED, WS_THICKFRAME,
};

const FX_MUTEX_NAME: &str = "Local\\ExplorerTagsFxConfigMutex";

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum BorderMode {
    Default,
    BorderlessFrame,
    FullBorderless,
}

impl BorderMode {
    pub fn as_index(self) -> i32 {
        match self {
            BorderMode::Default => 0,
            BorderMode::BorderlessFrame => 1,
            BorderMode::FullBorderless => 2,
        }
    }

    pub fn from_index(idx: i32) -> Self {
        match idx {
            1 => BorderMode::BorderlessFrame,
            2 => BorderMode::FullBorderless,
            _ => BorderMode::Default,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct ExplorerFxConfig {
    pub opacity_enabled: bool,
    pub active_opacity: u8,
    pub inactive_opacity: u8,
    pub border_mode: BorderMode,
    pub always_on_top: bool,
    pub hotkeys_enabled: bool,
    pub folder_size_enabled: bool,
    pub skip_system_folders: bool,
    pub skip_network_drives: bool,
    pub hide_focus_rect: bool,
    pub zebra_stripes: bool,
    pub zebra_opacity: u8,
    pub io_load: IoLoadProfile,
    pub folder_sizes_in_system_column: bool,
    pub mix_folders_when_sorting: bool,
    #[serde(default = "default_true")]
    pub size_column_after_name: bool,
    pub theme_mode: String, // "auto" | "dark" | "light"
    #[serde(default = "default_accent_preset")]
    pub accent_preset: String, // "violet" | "system" | "cyan" | "emerald" | "graphite"
    #[serde(default = "default_true")]
    pub auto_check_updates: bool,
}

fn default_accent_preset() -> String {
    "violet".to_string()
}

fn default_true() -> bool {
    true
}

impl Default for ExplorerFxConfig {
    fn default() -> Self {
        Self {
            opacity_enabled: false,
            active_opacity: 92,
            inactive_opacity: 84,
            border_mode: BorderMode::Default,
            always_on_top: false,
            hotkeys_enabled: true,
            folder_size_enabled: true,
            skip_system_folders: true,
            skip_network_drives: true,
            hide_focus_rect: false,
            zebra_stripes: false,
            zebra_opacity: 10,
            io_load: IoLoadProfile::Low,
            folder_sizes_in_system_column: true,
            mix_folders_when_sorting: false,
            size_column_after_name: true,
            theme_mode: "auto".to_string(),
            accent_preset: default_accent_preset(),
            auto_check_updates: true,
        }
    }
}

impl ExplorerFxConfig {
    pub fn storage_path() -> PathBuf {
        TagsStore::app_data_dir().join("explorer_fx.json")
    }

    pub fn load() -> Self {
        let path = Self::storage_path();
        let _guard = NamedMutexGuard::acquire(FX_MUTEX_NAME, 3000);
        let reg_size_after_name = explorer_tags_core::read_size_column_after_name_pref();
        if path.is_file() {
            if let Ok(text) = fs::read_to_string(&path) {
                if let Ok(mut cfg) = serde_json::from_str::<ExplorerFxConfig>(&text) {
                    cfg.opacity_enabled = false;
                    cfg.border_mode = BorderMode::Default;
                    cfg.always_on_top = false;
                    cfg.hide_focus_rect = false;
                    cfg.zebra_stripes = false;
                    cfg.active_opacity = cfg.active_opacity.clamp(30, 100);
                    cfg.inactive_opacity = cfg.inactive_opacity.clamp(30, 100);
                    cfg.size_column_after_name = reg_size_after_name;
                    return cfg;
                }
            }
        }
        Self {
            size_column_after_name: reg_size_after_name,
            ..Self::default()
        }
    }

    pub fn save(&self) -> Result<(), String> {
        let _guard = NamedMutexGuard::acquire(FX_MUTEX_NAME, 5000);
        let json = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        atomic_write_bytes(&Self::storage_path(), json.as_bytes())
    }

    pub fn to_snapshot(&self) -> ExplorerFxSnapshot {
        ExplorerFxSnapshot {
            hide_focus_rect: self.hide_focus_rect,
            zebra_stripes: self.zebra_stripes,
            zebra_opacity: self.zebra_opacity.clamp(2, 40),
            folder_sizes_in_system_column: self.folder_size_enabled && self.folder_sizes_in_system_column,
            mix_folders_when_sorting: self.mix_folders_when_sorting,
            skip_system_folders: self.skip_system_folders,
            skip_network_drives: self.skip_network_drives,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SavedWindowState {
    orig_style: isize,
    had_layered_originally: bool,
    applied_topmost: bool,
    last_alpha: Option<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ApplyTrigger {
    ForegroundChanged,
    FullSync,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ZOrderAction {
    None,
    SetTopmost,
    ClearTopmost,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct WindowFxActions {
    new_style: Option<isize>,
    set_layered_bit: Option<bool>,
    set_alpha: Option<u8>,
    z_order: ZOrderAction,
    refresh_frame: bool,
}

impl Default for WindowFxActions {
    fn default() -> Self {
        Self {
            new_style: None,
            set_layered_bit: None,
            set_alpha: None,
            z_order: ZOrderAction::None,
            refresh_frame: false,
        }
    }
}

fn target_alpha_for(is_active: bool, cfg: &ExplorerFxConfig) -> u8 {
    let pct = if is_active {
        cfg.active_opacity
    } else {
        cfg.inactive_opacity
    };
    ((pct as u16 * 255) / 100).clamp(75, 255) as u8
}

fn compute_window_fx_actions(
    trigger: ApplyTrigger,
    is_active: bool,
    cfg: &ExplorerFxConfig,
    mut saved: SavedWindowState,
    curr_style: isize,
    curr_ex: isize,
) -> (WindowFxActions, SavedWindowState) {
    let mut actions = WindowFxActions::default();
    let layered_flag = WS_EX_LAYERED.0 as isize;
    let has_layered = (curr_ex & layered_flag) != 0;

    if trigger == ApplyTrigger::ForegroundChanged {
        if !cfg.opacity_enabled {
            return (actions, saved);
        }
        let alpha = target_alpha_for(is_active, cfg);
        if saved.last_alpha == Some(alpha) && has_layered {
            return (actions, saved);
        }
        if !has_layered {
            actions.set_layered_bit = Some(true);
        }
        actions.set_alpha = Some(alpha);
        saved.last_alpha = Some(alpha);
        return (actions, saved);
    }

    // FullSync: 1. Режим рамки
    let target_style = match cfg.border_mode {
        BorderMode::Default => saved.orig_style,
        BorderMode::BorderlessFrame => (saved.orig_style) & !(WS_THICKFRAME.0 as isize),
        BorderMode::FullBorderless => {
            (saved.orig_style) & !((WS_CAPTION.0 | WS_THICKFRAME.0 | WS_BORDER.0) as isize)
        }
    };
    if curr_style != target_style {
        actions.new_style = Some(target_style);
        actions.refresh_frame = true;
    }

    // 2. Прозрачность (точечное управление битом WS_EX_LAYERED)
    if cfg.opacity_enabled {
        let alpha = target_alpha_for(is_active, cfg);
        if !has_layered {
            actions.set_layered_bit = Some(true);
        }
        if saved.last_alpha != Some(alpha) || !has_layered {
            actions.set_alpha = Some(alpha);
            saved.last_alpha = Some(alpha);
        }
    } else {
        if has_layered && !saved.had_layered_originally {
            actions.set_alpha = Some(255);
            actions.set_layered_bit = Some(false);
        }
        saved.last_alpha = None;
    }

    // 3. Always on Top: меняем Z-order только когда опция реально включается или снимается нами
    const WS_EX_TOPMOST_VAL: isize = 0x0000_0008;
    let is_topmost_now = (curr_ex & WS_EX_TOPMOST_VAL) != 0;
    if cfg.always_on_top {
        if !saved.applied_topmost || !is_topmost_now {
            actions.z_order = ZOrderAction::SetTopmost;
            saved.applied_topmost = true;
        }
    } else if saved.applied_topmost {
        actions.z_order = ZOrderAction::ClearTopmost;
        saved.applied_topmost = false;
    }

    (actions, saved)
}

struct FxRuntime {
    config: ExplorerFxConfig,
    saved: HashMap<isize, SavedWindowState>,
    hooks: Vec<isize>,
}

static FX_RUNTIME: OnceLock<Mutex<FxRuntime>> = OnceLock::new();
static FX_ANY_ACTIVE: AtomicBool = AtomicBool::new(false);
static FX_SAVED_NONEMPTY: AtomicBool = AtomicBool::new(false);

fn sync_fx_atomics(cfg: &ExplorerFxConfig) {
    let any = cfg.opacity_enabled
        || cfg.border_mode != BorderMode::Default
        || cfg.always_on_top;
    FX_ANY_ACTIVE.store(any, Ordering::Relaxed);
    crate::quick_look::mouse_hook::set_full_borderless_active(
        cfg.border_mode == BorderMode::FullBorderless,
    );
}

fn runtime() -> &'static Mutex<FxRuntime> {
    FX_RUNTIME.get_or_init(|| {
        let cfg = ExplorerFxConfig::load();
        sync_fx_atomics(&cfg);
        Mutex::new(FxRuntime {
            config: cfg,
            saved: HashMap::new(),
            hooks: Vec::new(),
        })
    })
}

pub fn get_config() -> ExplorerFxConfig {
    runtime().lock().unwrap().config.clone()
}

pub fn update_config(mut new_cfg: ExplorerFxConfig) {
    new_cfg.opacity_enabled = false;
    new_cfg.border_mode = BorderMode::Default;
    new_cfg.always_on_top = false;
    new_cfg.hide_focus_rect = false;
    new_cfg.zebra_stripes = false;
    new_cfg.active_opacity = new_cfg.active_opacity.clamp(30, 100);
    new_cfg.inactive_opacity = new_cfg.inactive_opacity.clamp(30, 100);
    let _ = new_cfg.save();
    let _ = explorer_tags_core::publish_fx_snapshot(&new_cfg.to_snapshot());
    sync_fx_atomics(&new_cfg);

    {
        let mut rt = runtime().lock().unwrap();
        rt.config = new_cfg;
    }

    restore_all_windows();
}

pub fn cycle_border_mode() -> ExplorerFxConfig {
    let mut cfg = get_config();
    cfg.border_mode = match cfg.border_mode {
        BorderMode::Default => BorderMode::BorderlessFrame,
        BorderMode::BorderlessFrame => BorderMode::FullBorderless,
        BorderMode::FullBorderless => BorderMode::Default,
    };
    update_config(cfg.clone());
    cfg
}

pub fn toggle_opacity() -> ExplorerFxConfig {
    let mut cfg = get_config();
    cfg.opacity_enabled = !cfg.opacity_enabled;
    update_config(cfg.clone());
    cfg
}

pub fn is_full_borderless_enabled() -> bool {
    runtime().lock().unwrap().config.border_mode == BorderMode::FullBorderless
}

pub fn is_hotkeys_enabled() -> bool {
    runtime().lock().unwrap().config.hotkeys_enabled
}

const CABINET_WCLASS_UTF16: &[u16] = &[
    b'C' as u16, b'a' as u16, b'b' as u16, b'i' as u16, b'n' as u16, b'e' as u16, b't' as u16,
    b'W' as u16, b'C' as u16, b'l' as u16, b'a' as u16, b's' as u16, b's' as u16,
];
const EXPLORE_WCLASS_UTF16: &[u16] = &[
    b'E' as u16, b'x' as u16, b'p' as u16, b'l' as u16, b'o' as u16, b'r' as u16, b'e' as u16,
    b'W' as u16, b'C' as u16, b'l' as u16, b'a' as u16, b's' as u16, b's' as u16,
];

#[inline]
fn is_explorer_frame_class_utf16(slice: &[u16]) -> bool {
    slice == CABINET_WCLASS_UTF16 || slice == EXPLORE_WCLASS_UTF16
}

pub fn is_explorer_frame_hwnd(hwnd: HWND) -> bool {
    if hwnd.0.is_null() {
        return false;
    }
    // SAFETY: Проверка валидности HWND и чтение имени класса в локальный буфер без аллокаций.
    unsafe {
        if !IsWindow(hwnd).as_bool() {
            return false;
        }
        let mut buf = [0u16; 64];
        let len = GetClassNameW(hwnd, &mut buf);
        if len <= 0 {
            return false;
        }
        is_explorer_frame_class_utf16(&buf[..len as usize])
    }
}

pub fn start_explorer_fx_controller() {
    restore_all_windows();
}

pub fn stop_explorer_fx_controller() {
    let hooks: Vec<isize> = {
        let mut rt = runtime().lock().unwrap();
        std::mem::take(&mut rt.hooks)
    };
    unsafe {
        for h in hooks {
            if h != 0 {
                let _ = UnhookWinEvent(HWINEVENTHOOK(h as *mut _));
            }
        }
    }
    restore_all_windows();
}

unsafe extern "system" fn win_event_proc(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    id_object: i32,
    _id_child: i32,
    _id_event_thread: u32,
    _dwms_event_time: u32,
) {
    if id_object != 0 || hwnd.0.is_null() {
        return;
    }

    if event == EVENT_OBJECT_DESTROY {
        if FX_SAVED_NONEMPTY.load(Ordering::Relaxed) {
            if let Ok(mut rt) = runtime().lock() {
                rt.saved.remove(&(hwnd.0 as isize));
                FX_SAVED_NONEMPTY.store(!rt.saved.is_empty(), Ordering::Relaxed);
            }
        }
        return;
    }

    if event == EVENT_SYSTEM_FOREGROUND {
        on_foreground_changed();
        return;
    }

    if event == EVENT_OBJECT_SHOW
        && FX_ANY_ACTIVE.load(Ordering::Relaxed)
        && is_explorer_frame_hwnd(hwnd)
        && IsWindowVisible(hwnd).as_bool()
    {
        let fg = GetForegroundWindow();
        let cfg = get_config();
        apply_to_single_window(hwnd, hwnd == fg, &cfg, ApplyTrigger::FullSync);
    }
}

fn on_foreground_changed() {
    let cfg = get_config();
    if !cfg.opacity_enabled {
        return;
    }

    let hwnds = collect_explorer_windows();
    if hwnds.is_empty() {
        return;
    }

    if cfg.active_opacity == cfg.inactive_opacity {
        let target_alpha = target_alpha_for(true, &cfg);
        let all_synced = {
            let rt = runtime().lock().unwrap();
            hwnds.iter().all(|h| {
                rt.saved
                    .get(&(h.0 as isize))
                    .map(|s| s.last_alpha == Some(target_alpha))
                    .unwrap_or(false)
            })
        };
        if all_synced {
            return;
        }
    }

    let fg = unsafe { GetForegroundWindow() };
    for hwnd in hwnds {
        apply_to_single_window(hwnd, hwnd == fg, &cfg, ApplyTrigger::ForegroundChanged);
    }
}

pub fn apply_to_all_explorer_windows() {
    let cfg = get_config();
    let fg = unsafe { GetForegroundWindow() };
    let hwnds = collect_explorer_windows();
    for hwnd in hwnds {
        apply_to_single_window(hwnd, hwnd == fg, &cfg, ApplyTrigger::FullSync);
    }
}

fn collect_explorer_windows() -> Vec<HWND> {
    let mut list: Vec<HWND> = Vec::new();
    unsafe {
        let _ = EnumWindows(
            Some(enum_windows_cb),
            LPARAM(&mut list as *mut Vec<HWND> as isize),
        );
    }
    list
}

unsafe extern "system" fn enum_windows_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
    if is_explorer_frame_hwnd(hwnd) && IsWindowVisible(hwnd).as_bool() {
        let list = &mut *(lparam.0 as *mut Vec<HWND>);
        list.push(hwnd);
    }
    BOOL(1)
}

fn apply_to_single_window(
    hwnd: HWND,
    is_active: bool,
    cfg: &ExplorerFxConfig,
    trigger: ApplyTrigger,
) {
    let key = hwnd.0 as isize;
    let should_manage = cfg.opacity_enabled
        || cfg.border_mode != BorderMode::Default
        || cfg.always_on_top;

    let saved_state = {
        let mut rt = runtime().lock().unwrap();
        let res = if !should_manage {
            rt.saved.remove(&key)
        } else {
            let layered_flag = WS_EX_LAYERED.0 as isize;
            let entry = rt.saved.entry(key).or_insert_with(|| unsafe {
                let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
                let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
                SavedWindowState {
                    orig_style: style,
                    had_layered_originally: (ex_style & layered_flag) != 0,
                    applied_topmost: false,
                    last_alpha: None,
                }
            });
            Some(*entry)
        };
        FX_SAVED_NONEMPTY.store(!rt.saved.is_empty(), Ordering::Relaxed);
        res
    };

    let Some(saved) = saved_state else {
        return;
    };

    if !should_manage {
        restore_single_window(hwnd, saved);
        return;
    }

    unsafe {
        let curr_style = GetWindowLongPtrW(hwnd, GWL_STYLE);
        let curr_ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let (mut actions, next_saved) =
            compute_window_fx_actions(trigger, is_active, cfg, saved, curr_style, curr_ex);

        // Взаимное исключение: при активном DirectComposition Glass нельзя вешать WS_EX_LAYERED или менять GWL_STYLE
        let glass_active = explorer_tags_core::load_glass_config().mode
            == explorer_glass_core::ExplorerBackdropMode::Glass;
        if glass_active {
            let layered_flag = WS_EX_LAYERED.0 as isize;
            if (curr_ex & layered_flag) != 0 {
                actions.set_layered_bit = Some(false);
            } else {
                actions.set_layered_bit = None;
            }
            actions.set_alpha = None;
            actions.new_style = None;
            actions.refresh_frame = false;
        }

        if next_saved != saved {
            if let Ok(mut rt) = runtime().lock() {
                if let Some(entry) = rt.saved.get_mut(&key) {
                    *entry = next_saved;
                }
            }
        }

        if let Some(new_style) = actions.new_style {
            let _ = SetWindowLongPtrW(hwnd, GWL_STYLE, new_style);
        }

        if let Some(enable_layered) = actions.set_layered_bit {
            let layered_flag = WS_EX_LAYERED.0 as isize;
            let next_ex = if enable_layered {
                curr_ex | layered_flag
            } else {
                curr_ex & !layered_flag
            };
            if next_ex != curr_ex {
                let _ = SetWindowLongPtrW(hwnd, GWL_EXSTYLE, next_ex);
            }
        }

        if let Some(alpha) = actions.set_alpha {
            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), alpha, LWA_ALPHA);
        }

        if actions.refresh_frame {
            let _ = SetWindowPos(
                hwnd,
                None,
                0,
                0,
                0,
                0,
                SWP_NOMOVE
                    | SWP_NOSIZE
                    | SWP_NOACTIVATE
                    | SWP_NOZORDER
                    | SWP_NOOWNERZORDER
                    | SWP_FRAMECHANGED,
            );
            let _ = RedrawWindow(hwnd, None, None, RDW_FRAME | RDW_INVALIDATE | RDW_ALLCHILDREN);
        }

        match actions.z_order {
            ZOrderAction::None => {}
            ZOrderAction::SetTopmost => {
                let _ = SetWindowPos(
                    hwnd,
                    HWND_TOPMOST,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
                );
            }
            ZOrderAction::ClearTopmost => {
                let _ = SetWindowPos(
                    hwnd,
                    HWND_NOTOPMOST,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
                );
            }
        }
    }
}

pub fn restore_all_windows() {
    let entries: Vec<(isize, SavedWindowState)> = {
        let mut rt = runtime().lock().unwrap();
        FX_SAVED_NONEMPTY.store(false, Ordering::Relaxed);
        rt.saved.drain().collect()
    };

    for (raw_hwnd, saved) in entries {
        let hwnd = HWND(raw_hwnd as *mut _);
        if unsafe { IsWindow(hwnd).as_bool() } {
            restore_single_window(hwnd, saved);
        }
    }
}

fn restore_single_window(hwnd: HWND, saved: SavedWindowState) {
    unsafe {
        let curr_style = GetWindowLongPtrW(hwnd, GWL_STYLE);
        let style_changed = curr_style != saved.orig_style;
        if style_changed {
            let _ = SetWindowLongPtrW(hwnd, GWL_STYLE, saved.orig_style);
        }

        if !saved.had_layered_originally {
            let curr_ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            let layered_flag = WS_EX_LAYERED.0 as isize;
            if (curr_ex & layered_flag) != 0 {
                let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA);
                let _ = SetWindowLongPtrW(hwnd, GWL_EXSTYLE, curr_ex & !layered_flag);
            }
        }

        if style_changed {
            let _ = SetWindowPos(
                hwnd,
                None,
                0,
                0,
                0,
                0,
                SWP_NOMOVE
                    | SWP_NOSIZE
                    | SWP_NOACTIVATE
                    | SWP_NOZORDER
                    | SWP_NOOWNERZORDER
                    | SWP_FRAMECHANGED,
            );
            let _ = RedrawWindow(hwnd, None, None, RDW_FRAME | RDW_INVALIDATE | RDW_ALLCHILDREN);
        }

        if saved.applied_topmost {
            let _ = SetWindowPos(
                hwnd,
                HWND_NOTOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_foreground_change_never_touches_z_order_or_style() {
        let mut cfg = ExplorerFxConfig::default();
        cfg.opacity_enabled = true;
        cfg.active_opacity = 95;
        cfg.inactive_opacity = 80;
        cfg.always_on_top = false;

        let saved = SavedWindowState {
            orig_style: 0x16CF0000,
            had_layered_originally: false,
            applied_topmost: false,
            last_alpha: Some(242),
        };
        let layered = WS_EX_LAYERED.0 as isize;
        let (actions, next) = compute_window_fx_actions(
            ApplyTrigger::ForegroundChanged,
            false,
            &cfg,
            saved,
            0x16CF0000,
            layered,
        );

        assert_eq!(actions.z_order, ZOrderAction::None);
        assert_eq!(actions.new_style, None);
        assert!(!actions.refresh_frame);
        assert_eq!(actions.set_layered_bit, None);
        assert_eq!(actions.set_alpha, Some(204));
        assert_eq!(next.last_alpha, Some(204));
    }

    #[test]
    fn test_foreground_change_noop_when_active_equals_inactive_opacity() {
        let mut cfg = ExplorerFxConfig::default();
        cfg.opacity_enabled = true;
        cfg.active_opacity = 80;
        cfg.inactive_opacity = 80;

        let saved = SavedWindowState {
            orig_style: 0x16CF0000,
            had_layered_originally: false,
            applied_topmost: false,
            last_alpha: Some(204),
        };
        let layered = WS_EX_LAYERED.0 as isize;
        let (actions, _) = compute_window_fx_actions(
            ApplyTrigger::ForegroundChanged,
            false,
            &cfg,
            saved,
            0x16CF0000,
            layered,
        );

        assert_eq!(actions, WindowFxActions::default());
    }

    #[test]
    fn test_topmost_toggle_sets_and_clears_once_then_leaves_z_order_alone() {
        let mut cfg = ExplorerFxConfig::default();
        cfg.opacity_enabled = true;
        cfg.always_on_top = true;

        let saved0 = SavedWindowState {
            orig_style: 0x16CF0000,
            had_layered_originally: false,
            applied_topmost: false,
            last_alpha: None,
        };
        let (a1, s1) =
            compute_window_fx_actions(ApplyTrigger::FullSync, true, &cfg, saved0, 0x16CF0000, 0);
        assert_eq!(a1.z_order, ZOrderAction::SetTopmost);
        assert!(s1.applied_topmost);

        cfg.always_on_top = false;
        let (a2, s2) =
            compute_window_fx_actions(ApplyTrigger::FullSync, true, &cfg, s1, 0x16CF0000, 0x0008_0008);
        assert_eq!(a2.z_order, ZOrderAction::ClearTopmost);
        assert!(!s2.applied_topmost);

        let (a3, s3) =
            compute_window_fx_actions(ApplyTrigger::FullSync, false, &cfg, s2, 0x16CF0000, 0x0008_0000);
        assert_eq!(a3.z_order, ZOrderAction::None);
        assert!(!s3.applied_topmost);
    }

    #[test]
    fn test_full_sync_preserves_other_ex_style_bits() {
        let cfg = ExplorerFxConfig::default(); // opacity_enabled = false
        let saved = SavedWindowState {
            orig_style: 0x16CF0000,
            had_layered_originally: false,
            applied_topmost: false,
            last_alpha: Some(204),
        };
        let extra_bit = 0x0004_0000isize; // WS_EX_APPWINDOW
        let curr_ex = (WS_EX_LAYERED.0 as isize) | extra_bit;
        let (actions, next) =
            compute_window_fx_actions(ApplyTrigger::FullSync, true, &cfg, saved, 0x16CF0000, curr_ex);

        assert_eq!(actions.set_layered_bit, Some(false));
        assert_eq!(actions.set_alpha, Some(255));
        assert_eq!(actions.z_order, ZOrderAction::None);
        assert_eq!(next.last_alpha, None);
    }

    #[test]
    fn test_is_explorer_frame_class_utf16_no_alloc() {
        let cab: Vec<u16> = "CabinetWClass".encode_utf16().collect();
        let exp: Vec<u16> = "ExploreWClass".encode_utf16().collect();
        let other: Vec<u16> = "Notepad".encode_utf16().collect();
        assert!(is_explorer_frame_class_utf16(&cab));
        assert!(is_explorer_frame_class_utf16(&exp));
        assert!(!is_explorer_frame_class_utf16(&other));
    }

    #[test]
    fn test_legacy_fx_json_defaults_size_column_after_name_to_true() {
        let legacy_json = r#"{"folder_size_enabled":true,"mix_folders_when_sorting":false}"#;
        let cfg: ExplorerFxConfig = serde_json::from_str(legacy_json).expect("deserialize legacy");
        assert!(cfg.size_column_after_name);
    }
}
