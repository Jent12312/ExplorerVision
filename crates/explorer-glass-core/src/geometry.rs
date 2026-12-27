use windows::Win32::Foundation::{BOOL, HWND, RECT};
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::UI::HiDpi::{
    AreDpiAwarenessContextsEqual, GetThreadDpiAwarenessContext, SetThreadDpiAwarenessContext,
    DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClassNameW, GetWindow, GetWindowRect, IsIconic, IsWindow, IsWindowVisible, GW_HWNDNEXT,
    GW_HWNDPREV,
};

/// RAII guard temporarily switching the current thread to Per-Monitor DPI Aware V2
/// so `GetWindowRect`, `DWMWA_EXTENDED_FRAME_BOUNDS`, `SetWindowPos`, and virtual-screen
/// metrics operate in true physical pixels even inside DPI-unaware / system-aware Explorer threads.
pub struct DpiContextGuard {
    prev: Option<DPI_AWARENESS_CONTEXT>,
}

impl DpiContextGuard {
    pub fn enter_pm_v2() -> Self {
        // SAFETY: Switching the current thread DPI awareness context to PMv2 and saving the previous one to restore on Drop.
        let prev = unsafe {
            let cur = GetThreadDpiAwarenessContext();
            if AreDpiAwarenessContextsEqual(cur, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2).as_bool() {
                None
            } else {
                let old = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
                if old.is_invalid() {
                    None
                } else {
                    Some(old)
                }
            }
        };
        Self { prev }
    }
}

impl Drop for DpiContextGuard {
    fn drop(&mut self) {
        if let Some(old) = self.prev.take() {
            // SAFETY: Restoring the thread's original DPI awareness context saved by `enter_pm_v2`.
            unsafe {
                let _ = SetThreadDpiAwarenessContext(old);
            }
        }
    }
}

/// Returns `true` when the calling thread is already Per-Monitor DPI Aware V2.
pub fn is_thread_per_monitor_v2() -> bool {
    // SAFETY: Stateless query of the current thread's DPI awareness context.
    unsafe {
        let cur = GetThreadDpiAwarenessContext();
        AreDpiAwarenessContextsEqual(cur, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2).as_bool()
    }
}

/// Computes the DirectComposition visual offset aligning the virtual-desktop-origin backdrop to `window_rect`.
pub fn compute_backdrop_offset(window_rect: RECT, virtual_left: i32, virtual_top: i32) -> (f32, f32) {
    (
        -(window_rect.left - virtual_left) as f32,
        -(window_rect.top - virtual_top) as f32,
    )
}

/// Rounds surface dimensions up to 256px buckets (clamped 256..=8192) to avoid reallocations during live resize.
pub fn noise_surface_bucket(width: u32, height: u32) -> (u32, u32) {
    let round_up = |v: u32| -> u32 {
        let clamped = v.clamp(1, 8192);
        clamped.div_ceil(256) * 256
    };
    (round_up(width), round_up(height))
}

/// Builds a deduplicated `phwndsExclude` slice starting with `self_hwnd` followed by visible windows above it.
pub fn build_exclude_list(self_hwnd: isize, above_hwnds: &[isize]) -> Vec<isize> {
    let mut out = Vec::with_capacity(1 + above_hwnds.len());
    if self_hwnd != 0 {
        out.push(self_hwnd);
    }
    for &h in above_hwnds {
        if h != 0 && !out.contains(&h) {
            out.push(h);
        }
    }
    out
}

fn utf16_eq_ascii(slice: &[u16], ascii: &str) -> bool {
    let bytes = ascii.as_bytes();
    if slice.len() != bytes.len() {
        return false;
    }
    slice
        .iter()
        .zip(bytes.iter())
        .all(|(&w, &b)| w == b as u16)
}

pub fn rects_intersect(a: RECT, b: RECT) -> bool {
    a.left < b.right && a.right > b.left && a.top < b.bottom && a.bottom > b.top
}

fn is_ignored_z_class(hwnd: HWND) -> bool {
    let mut cls = [0u16; 64];
    // SAFETY: Reading Win32 class name into a stack buffer for a live HWND.
    let len = unsafe { GetClassNameW(hwnd, &mut cls) };
    if len <= 0 {
        return false;
    }
    let slice = &cls[..len as usize];
    utf16_eq_ascii(slice, "Progman")
        || utf16_eq_ascii(slice, "WorkerW")
        || utf16_eq_ascii(slice, "tooltips_class32")
        || utf16_eq_ascii(slice, "MSCTFIME UI")
        || utf16_eq_ascii(slice, "IME")
}

fn is_window_render_eligible(hwnd: HWND, filter_rect: Option<RECT>) -> Option<RECT> {
    // SAFETY: Querying Win32 validity, visibility, iconic state, cloaked state, and rect for `hwnd`.
    unsafe {
        if !IsWindow(hwnd).as_bool() || !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool()
        {
            return None;
        }
        // Most windows never reach a thin taskbar. Reject them before querying
        // the compositor and window class on every movement update.
        let mut rc = RECT::default();
        if GetWindowRect(hwnd, &mut rc).is_err()
            || rc.right <= rc.left
            || rc.bottom <= rc.top
            || filter_rect.is_some_and(|filter| !rects_intersect(rc, filter))
        {
            return None;
        }
        let mut cloaked: u32 = 0;
        let hr = DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            &mut cloaked as *mut u32 as *mut _,
            std::mem::size_of::<u32>() as u32,
        );
        if hr.is_ok() && cloaked != 0 {
            return None;
        }
        if is_ignored_z_class(hwnd) {
            return None;
        }
        Some(rc)
    }
}

/// Walks Z-order above `target` (`GW_HWNDPREV`) and collects visible, non-cloaked top-level HWNDs to exclude from backdrop capture.
pub fn collect_above_visible_hwnds(target: HWND) -> Vec<HWND> {
    let mut above = Vec::new();
    let mut cur = target;
    // Cap traversal to avoid pathological loops if Z-order mutates concurrently.
    for _ in 0..512 {
        // SAFETY: `GetWindow(..., GW_HWNDPREV)` returns the previous sibling HWND or error/null at top of Z-order.
        let prev = unsafe { GetWindow(cur, GW_HWNDPREV) };
        let Ok(prev_hwnd) = prev else {
            break;
        };
        if prev_hwnd.0.is_null() {
            break;
        }
        cur = prev_hwnd;

        if is_window_render_eligible(prev_hwnd, None).is_some() {
            above.push(prev_hwnd);
        }
    }
    let _ = BOOL(1);
    above
}

/// Computes an FNV-1a signature of visible non-desktop windows below `target` (`GW_HWNDNEXT`)
/// so `#164` refreshes when background windows open, close, minimize, restore, move, or reorder.
pub fn compute_below_window_signature(target: HWND) -> u64 {
    compute_below_window_signature_excluding(target, HWND::default())
}

pub fn compute_below_window_signature_excluding(target: HWND, skip_hwnd: HWND) -> u64 {
    compute_below_window_signature_internal(target, skip_hwnd, None)
}

/// Computes an FNV-1a signature of visible non-desktop windows below `target` that intersect
/// `target_rect`, avoiding `#164` churn from windows on another monitor or outside the glass area.
pub fn compute_below_window_signature_for_rect(
    target: HWND,
    skip_hwnd: HWND,
    target_rect: RECT,
) -> u64 {
    compute_below_window_signature_internal(target, skip_hwnd, Some(target_rect))
}

fn compute_below_window_signature_internal(
    target: HWND,
    skip_hwnd: HWND,
    filter_rect: Option<RECT>,
) -> u64 {
    const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const FNV_PRIME: u64 = 0x0100_0000_01b3;

    let mut hash = FNV_OFFSET;
    let mut fold = |v: u64| {
        for b in v.to_le_bytes() {
            hash ^= b as u64;
            hash = hash.wrapping_mul(FNV_PRIME);
        }
    };

    let mut cur = target;
    for _ in 0..512 {
        // SAFETY: `GetWindow(..., GW_HWNDNEXT)` returns the next sibling HWND in Z-order.
        let next = unsafe { GetWindow(cur, GW_HWNDNEXT) };
        let Ok(next_hwnd) = next else {
            break;
        };
        if next_hwnd.0.is_null() {
            break;
        }
        cur = next_hwnd;

        if !skip_hwnd.0.is_null() && next_hwnd == skip_hwnd {
            continue;
        }
        if let Some(rc) = is_window_render_eligible(next_hwnd, filter_rect) {
            fold(next_hwnd.0 as usize as u64);
            fold(rc.left as i64 as u64);
            fold(rc.top as i64 as u64);
            fold(rc.right as i64 as u64);
            fold(rc.bottom as i64 as u64);
        }
    }
    hash
}

/// Clamps the blur ROI clip rectangle to `[0..vw, 0..vh]` while ensuring `right >= left` and `bottom >= top`.
pub fn clamp_roi_clip(
    rel_x: f32,
    rel_y: f32,
    cw: f32,
    ch: f32,
    pad: f32,
    vw: f32,
    vh: f32,
) -> D2D_RECT_F {
    let max_w = vw.max(1.0);
    let max_h = vh.max(1.0);
    let left = (rel_x - pad).clamp(0.0, max_w);
    let top = (rel_y - pad).clamp(0.0, max_h);
    let right = (rel_x + cw + pad).clamp(left, max_w);
    let bottom = (rel_y + ch + pad).clamp(top, max_h);
    D2D_RECT_F {
        left,
        top,
        right,
        bottom,
    }
}

/// Computes the physical-pixel corner radius, scaling by DPI and returning `0.0` when maximized.
pub fn effective_corner_radius_px(corner_radius_dip: f32, dpi: u32, is_maximized: bool) -> f32 {
    if is_maximized || corner_radius_dip <= 0.0 {
        return 0.0;
    }
    let scale = (dpi.max(96) as f32) / 96.0;
    (corner_radius_dip.clamp(0.0, 24.0) * scale).round()
}

/// Converts DWM extended frame bounds into window-local coordinates for `SetWindowRgn`.
pub fn compute_local_frame_rgn_rect(win_rect: RECT, frame_rect: RECT) -> RECT {
    let win_w = (win_rect.right - win_rect.left).max(1);
    let win_h = (win_rect.bottom - win_rect.top).max(1);
    let left = (frame_rect.left - win_rect.left).clamp(0, win_w - 1);
    let top = (frame_rect.top - win_rect.top).clamp(0, win_h - 1);
    let right = (frame_rect.right - win_rect.left).clamp(left + 1, win_w);
    let bottom = (frame_rect.bottom - win_rect.top).clamp(top + 1, win_h);
    RECT {
        left,
        top,
        right,
        bottom,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_virtual_desktop_offset_negative_monitor() {
        let win_rect = RECT {
            left: -1200,
            top: -100,
            right: -400,
            bottom: 500,
        };
        let (ox, oy) = compute_backdrop_offset(win_rect, -1920, -200);
        assert_eq!(ox, -720.0);
        assert_eq!(oy, -100.0);
    }

    #[test]
    fn test_noise_surface_bucket_avoids_churn() {
        assert_eq!(noise_surface_bucket(1, 1), (256, 256));
        assert_eq!(noise_surface_bucket(960, 620), (1024, 768));
        assert_eq!(noise_surface_bucket(1000, 700), (1024, 768));
        assert_eq!(noise_surface_bucket(10000, 9000), (8192, 8192));
    }

    #[test]
    fn test_exclude_list_always_contains_self_and_deduplicates() {
        let list = build_exclude_list(100, &[200, 100, 0, 300, 200]);
        assert_eq!(list, vec![100, 200, 300]);
    }

    #[test]
    fn test_clamp_roi_clip_bounds() {
        let near_origin = clamp_roi_clip(4.0, 6.0, 400.0, 300.0, 28.0, 1920.0, 1080.0);
        assert_eq!(near_origin.left, 0.0);
        assert_eq!(near_origin.top, 0.0);
        assert_eq!(near_origin.right, 432.0);
        assert_eq!(near_origin.bottom, 334.0);

        let past_edge = clamp_roi_clip(1700.0, 900.0, 400.0, 300.0, 28.0, 1920.0, 1080.0);
        assert_eq!(past_edge.left, 1672.0);
        assert_eq!(past_edge.top, 872.0);
        assert_eq!(past_edge.right, 1920.0);
        assert_eq!(past_edge.bottom, 1080.0);

        let interior = clamp_roi_clip(100.0, 120.0, 400.0, 300.0, 20.0, 1920.0, 1080.0);
        assert_eq!(interior.left, 80.0);
        assert_eq!(interior.top, 100.0);
        assert_eq!(interior.right, 520.0);
        assert_eq!(interior.bottom, 440.0);
    }

    #[test]
    fn test_effective_corner_radius_scales_with_dpi_and_zeroes_on_maximize() {
        assert_eq!(effective_corner_radius_px(8.0, 96, false), 8.0);
        assert_eq!(effective_corner_radius_px(8.0, 144, false), 12.0);
        assert_eq!(effective_corner_radius_px(8.0, 192, false), 16.0);
        assert_eq!(effective_corner_radius_px(8.0, 144, true), 0.0);
        assert_eq!(effective_corner_radius_px(0.0, 96, false), 0.0);
    }

    #[test]
    fn test_compute_local_frame_rgn_rect_accounts_for_win10_insets() {
        let win_rc = RECT {
            left: 100,
            top: 200,
            right: 914,
            bottom: 707,
        };
        let frame_rc = RECT {
            left: 107,
            top: 200,
            right: 907,
            bottom: 700,
        };
        let local = compute_local_frame_rgn_rect(win_rc, frame_rc);
        assert_eq!(local.left, 7);
        assert_eq!(local.top, 0);
        assert_eq!(local.right, 807);
        assert_eq!(local.bottom, 500);
    }

    #[test]
    fn test_rects_intersect_dual_monitor() {
        let mon_left = RECT {
            left: -1920,
            top: 0,
            right: 0,
            bottom: 1080,
        };
        let mon_right = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        let spanning = RECT {
            left: -200,
            top: 100,
            right: 400,
            bottom: 700,
        };
        assert!(!rects_intersect(mon_left, mon_right));
        assert!(rects_intersect(mon_left, spanning));
        assert!(rects_intersect(mon_right, spanning));
    }
}
