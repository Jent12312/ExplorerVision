use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use explorer_tags_core::TagsStore;
use windows::Win32::Foundation::{BOOL, HWND, LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{
    RedrawWindow, WindowFromDC, HDC, RDW_ALLCHILDREN, RDW_FRAME, RDW_INVALIDATE,
};
use windows::Win32::System::ProcessStatus::{
    K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetGuiResources, GR_GDIOBJECTS, GR_USEROBJECTS,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, GetAncestor, GetClassNameW, GetClientRect, GetWindowLongPtrW, GetWindowRect,
    IsWindowVisible, GA_PARENT, GWL_EXSTYLE, GWL_STYLE,
};

const DIAG_WINDOW_MS: u64 = 2000;

static DIAG_ACTIVE: AtomicBool = AtomicBool::new(false);
static DIAG_DEADLINE_MS: AtomicU64 = AtomicU64::new(0);
static LAST_DIAG_SEQ: AtomicU64 = AtomicU64::new(0);
static DIAG_STATE: OnceLock<Mutex<DiagState>> = OnceLock::new();

#[derive(Default)]
struct DiagState {
    seq: u64,
    root_info: String,
    hwnd_tree: Vec<String>,
    theme_draws: HashSet<String>,
    gdi_fills: HashSet<String>,
}

impl DiagState {
    fn format_report(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!("=== Explorer Glass Diagnostic Report (seq={}) ===\n", self.seq));
        if !self.root_info.is_empty() {
            out.push_str(&format!("Root: {}\n", self.root_info));
        }

        out.push_str("\n--- Child HWND Tree ---\n");
        if self.hwnd_tree.is_empty() {
            out.push_str("(none)\n");
        } else {
            for line in &self.hwnd_tree {
                out.push_str(line);
                out.push('\n');
            }
        }

        out.push_str("\n--- UxTheme DrawThemeBackground(Ex) Calls ---\n");
        let mut themes: Vec<&String> = self.theme_draws.iter().collect();
        themes.sort();
        if themes.is_empty() {
            out.push_str("(none)\n");
        } else {
            for line in themes {
                out.push_str(line);
                out.push('\n');
            }
        }

        out.push_str("\n--- GDI / DirectUI Fills ---\n");
        let mut gdis: Vec<&String> = self.gdi_fills.iter().collect();
        gdis.sort();
        if gdis.is_empty() {
            out.push_str("(none)\n");
        } else {
            for line in gdis {
                out.push_str(line);
                out.push('\n');
            }
        }
        out
    }
}

fn state_lock() -> &'static Mutex<DiagState> {
    DIAG_STATE.get_or_init(|| Mutex::new(DiagState::default()))
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[inline]
pub fn is_diag_active() -> bool {
    DIAG_ACTIVE.load(Ordering::Acquire)
}

pub unsafe fn dc_hwnd_class(hdc: HDC) -> String {
    let hwnd = WindowFromDC(hdc);
    read_hwnd_class(hwnd)
}

unsafe fn read_hwnd_class(hwnd: HWND) -> String {
    if hwnd.0.is_null() {
        return "<null>".to_string();
    }
    let mut cls = [0u16; 96];
    let len = GetClassNameW(hwnd, &mut cls);
    if len <= 0 {
        return "<unknown>".to_string();
    }
    String::from_utf16_lossy(&cls[..len as usize])
}

struct EnumCtx {
    root: HWND,
    lines: Vec<String>,
}

unsafe extern "system" fn enum_child_diag_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let ctx = &mut *(lparam.0 as *mut EnumCtx);
    let cls = read_hwnd_class(hwnd);
    let parent = GetAncestor(hwnd, GA_PARENT);
    let parent_cls = read_hwnd_class(parent);
    let visible = IsWindowVisible(hwnd).as_bool();
    let style = GetWindowLongPtrW(hwnd, GWL_STYLE) as usize;
    let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as usize;
    let mut wr = RECT::default();
    let _ = GetWindowRect(hwnd, &mut wr);
    let mut cr = RECT::default();
    let _ = GetClientRect(hwnd, &mut cr);

    let depth = if parent == ctx.root { 1 } else { 2 };
    ctx.lines.push(format!(
        "d={depth} hwnd=0x{:X} parent=0x{:X}({parent_cls}) cls=\"{cls}\" vis={visible} wr=({},{},{},{}) cr=({}x{}) style=0x{style:08X} ex=0x{ex_style:08X}",
        hwnd.0 as usize,
        parent.0 as usize,
        wr.left,
        wr.top,
        wr.right,
        wr.bottom,
        cr.right - cr.left,
        cr.bottom - cr.top,
    ));
    BOOL(1)
}

pub unsafe fn trigger_diag_capture(seq: u64, root_hwnd: HWND) {
    if seq == 0 || root_hwnd.0.is_null() {
        return;
    }
    let prev = LAST_DIAG_SEQ.load(Ordering::Acquire);
    if seq == prev {
        return;
    }
    if LAST_DIAG_SEQ
        .compare_exchange(prev, seq, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }

    let root_cls = read_hwnd_class(root_hwnd);
    let mut wr = RECT::default();
    let _ = GetWindowRect(root_hwnd, &mut wr);
    let mut cr = RECT::default();
    let _ = GetClientRect(root_hwnd, &mut cr);
    let style = GetWindowLongPtrW(root_hwnd, GWL_STYLE) as usize;
    let ex_style = GetWindowLongPtrW(root_hwnd, GWL_EXSTYLE) as usize;
    let root_info = format!(
        "hwnd=0x{:X} cls=\"{root_cls}\" wr=({},{},{},{}) cr=({}x{}) style=0x{style:08X} ex=0x{ex_style:08X}",
        root_hwnd.0 as usize,
        wr.left,
        wr.top,
        wr.right,
        wr.bottom,
        cr.right - cr.left,
        cr.bottom - cr.top,
    );

    let mut ctx = EnumCtx {
        root: root_hwnd,
        lines: Vec::new(),
    };
    let _ = EnumChildWindows(
        root_hwnd,
        Some(enum_child_diag_proc),
        LPARAM(&mut ctx as *mut EnumCtx as isize),
    );

    if let Ok(mut guard) = state_lock().lock() {
        guard.seq = seq;
        guard.root_info = root_info;
        guard.hwnd_tree = ctx.lines;
        guard.theme_draws.clear();
        guard.gdi_fills.clear();
    }

    DIAG_DEADLINE_MS.store(now_ms().saturating_add(DIAG_WINDOW_MS), Ordering::Release);
    DIAG_ACTIVE.store(true, Ordering::Release);

    let _ = RedrawWindow(
        root_hwnd,
        None,
        None,
        RDW_FRAME | RDW_INVALIDATE | RDW_ALLCHILDREN,
    );
}

pub fn record_theme_draw(
    full_cls: &str,
    part: i32,
    state: i32,
    cleared: bool,
    w: i32,
    h: i32,
    hwnd_cls: &str,
) {
    if !is_diag_active() {
        return;
    }
    let line = format!(
        "cls=\"{full_cls}\" part={part} state={state} cleared={cleared} size={w}x{h} hwnd_cls=\"{hwnd_cls}\""
    );
    if let Ok(mut guard) = state_lock().lock() {
        if guard.theme_draws.len() < 1024 {
            guard.theme_draws.insert(line);
        }
    }
}

pub fn record_gdi_fill(
    source: &str,
    hwnd_cls: &str,
    w: i32,
    h: i32,
    color_rgb: u32,
    cleared: bool,
) {
    if !is_diag_active() {
        return;
    }
    let line = format!(
        "src={source} hwnd_cls=\"{hwnd_cls}\" size={w}x{h} rgb=0x{color_rgb:06X} cleared={cleared}"
    );
    if let Ok(mut guard) = state_lock().lock() {
        if guard.gdi_fills.len() < 1024 {
            guard.gdi_fills.insert(line);
        }
    }
}

pub fn flush_if_expired() {
    if !is_diag_active() {
        return;
    }
    let deadline = DIAG_DEADLINE_MS.load(Ordering::Acquire);
    if now_ms() < deadline {
        return;
    }
    if DIAG_ACTIVE
        .compare_exchange(true, false, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }

    let mut report = match state_lock().lock() {
        Ok(guard) => guard.format_report(),
        Err(_) => return,
    };

    let tb_lines = crate::taskbar_glass::dump_taskbar_diag_lines();
    report.push_str("\n--- Taskbar Glass ---\n");
    if tb_lines.is_empty() {
        report.push_str("(none)\n");
    } else {
        for line in tb_lines {
            report.push_str(&line);
            report.push('\n');
        }
    }

    report.push_str("\n--- Multi-Monitor & Desktop Backdrop ---\n");
    for line in explorer_glass_core::collect_backdrop_diag_lines() {
        report.push_str(&line);
        report.push('\n');
    }

    report.push_str("\n--- Process Memory & Handles ---\n");
    report.push_str(&collect_process_memory_diag_line());
    report.push('\n');

    let dir = TagsStore::app_data_dir();
    let _ = std::fs::create_dir_all(&dir);
    let log_path = dir.join("glass_diag.log");
    let _ = std::fs::write(log_path, report.as_bytes());
}

fn collect_process_memory_diag_line() -> String {
    let mut pmc = PROCESS_MEMORY_COUNTERS_EX {
        cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        ..Default::default()
    };
    // SAFETY: Querying process working set, private bytes, and GDI/USER handle counts for the current process.
    let (ws_bytes, priv_bytes, gdi_objs, user_objs) = unsafe {
        let proc_h = GetCurrentProcess();
        let ok = K32GetProcessMemoryInfo(
            proc_h,
            (&mut pmc as *mut PROCESS_MEMORY_COUNTERS_EX).cast::<PROCESS_MEMORY_COUNTERS>(),
            std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        )
        .as_bool();
        let ws = if ok { pmc.WorkingSetSize } else { 0 };
        let priv_b = if ok { pmc.PrivateUsage } else { 0 };
        let gdi = GetGuiResources(proc_h, GR_GDIOBJECTS);
        let usr = GetGuiResources(proc_h, GR_USEROBJECTS);
        (ws, priv_b, gdi, usr)
    };
    format!(
        "pid={} working_set={:.2}MB ({}B) private_bytes={:.2}MB ({}B) gdi_handles={} user_handles={} surfaces(explorer={}, taskbar={}, overflow={}, uwp={}) shared_ctx_alive={}",
        std::process::id(),
        ws_bytes as f64 / (1024.0 * 1024.0),
        ws_bytes,
        priv_bytes as f64 / (1024.0 * 1024.0),
        priv_bytes,
        gdi_objs,
        user_objs,
        crate::explorer_glass::active_explorer_surface_count(),
        crate::taskbar_glass::active_taskbar_surface_count(),
        crate::tray_overflow_glass::active_overflow_surface_count(),
        crate::uwp_shell_glass::active_uwp_surface_count(),
        crate::explorer_glass::existing_shared_glass_ctx().is_some(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_diag_deduplication_and_summary_format() {
        let mut st = DiagState::default();
        st.seq = 42;
        st.root_info = "hwnd=0x1234 cls=\"CabinetWClass\"".to_string();
        st.hwnd_tree.push("d=1 cls=\"UIRibbonCommandBarDock\"".to_string());
        st.theme_draws
            .insert("cls=\"Header\" part=1 state=4 cleared=false size=120x24 hwnd_cls=\"SysHeader32\"".to_string());
        st.theme_draws
            .insert("cls=\"Header\" part=1 state=4 cleared=false size=120x24 hwnd_cls=\"SysHeader32\"".to_string());
        st.gdi_fills
            .insert("src=FillRect hwnd_cls=\"NetUIHWND\" size=500x90 rgb=0x202020 cleared=false".to_string());

        let report = st.format_report();
        assert!(report.contains("seq=42"));
        assert!(report.contains("UIRibbonCommandBarDock"));
        assert_eq!(report.matches("cls=\"Header\" part=1 state=4").count(), 1);
        assert!(report.contains("src=FillRect hwnd_cls=\"NetUIHWND\""));
    }
}
