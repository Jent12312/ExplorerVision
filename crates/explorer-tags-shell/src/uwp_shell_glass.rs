//! Start and Search share live compositor visuals. The UWP hosts supply panel
//! bounds and keep their native brushes until the corresponding host is visible.
use std::cell::RefCell;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use explorer_glass_core::{DpiContextGuard, GlassSurface, SurfaceStyle};
use explorer_tags_core::{
    publish_uwp_backdrops, read_uwp_surface_reports, GlassLivePayload, GlassUwpSurfaceReport,
    GLASS_UWP_CLIP_APPLIED,
};
use windows::core::w;
use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, GetClassNameW, GetWindowRect, GetWindowThreadProcessId, IsIconic,
    IsWindowVisible, PostMessageW, RegisterWindowMessageW,
};

use crate::explorer_glass::{
    cached_is_dark, current_glass_payload, existing_shared_glass_ctx, handle_glass_error,
    is_glass_mode_active, schedule_idle_trim, shared_glass_ctx, trim_shared_glass_ctx,
};

const UWP_IDLE_TEARDOWN_SECS: u64 = 8;

static UWP_ANY_VISIBLE: AtomicBool = AtomicBool::new(false);
static UWP_ACTIVE_SURFACE_COUNT: AtomicUsize = AtomicUsize::new(0);

pub fn is_any_uwp_flyout_visible() -> bool {
    UWP_ANY_VISIBLE.load(Ordering::Acquire)
}

pub fn active_uwp_surface_count() -> usize {
    UWP_ACTIVE_SURFACE_COUNT.load(Ordering::Acquire)
}

/// Handshake contract with `ExplorerGlassUwp.dll`:
/// Only round the DComp backdrop when the UWP host explicitly confirmed
/// hardware `CompositionGeometricClip` at a matching radius (`<= 0.5` DIP delta).
/// Legacy/unclipped UWP DLLs (`clip_flags == 0` or `GLASS_UWP_CLIP_FAILED`) safely fall back to `0.0`.
pub fn effective_uwp_corner_radius(requested_dip: f32, report: GlassUwpSurfaceReport) -> f32 {
    if requested_dip <= 0.5 {
        return 0.0;
    }
    if (report.clip_flags & GLASS_UWP_CLIP_APPLIED) == 0 {
        return 0.0;
    }
    let clipped_dip = (report.clipped_radius_tenths as f32) / 10.0;
    if (clipped_dip - requested_dip).abs() <= 0.5 {
        requested_dip
    } else {
        0.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Panel {
    Start,
    Search,
}

#[derive(Default)]
struct Flyout {
    target: HWND,
    pid: u32,
    reported_visible: bool,
    // Start's CoreWindow can span the whole work area. Only reuse a panel
    // measured for the same CoreWindow and the same monitor bounds.
    bounds: Option<(RECT, RECT)>,
    surface: Option<GlassSurface>,
    style: Option<SurfaceStyle>,
    hidden_since: Option<Instant>,
}

#[derive(Default)]
struct ShellGlass {
    start: Flyout,
    search: Flyout,
    retry_until: Option<Instant>,
}

thread_local! {
    static GLASS: RefCell<ShellGlass> = RefCell::new(ShellGlass::default());
}

fn valid_rect(rc: RECT) -> bool {
    rc.right.saturating_sub(rc.left) >= 120 && rc.bottom.saturating_sub(rc.top) >= 120
}

fn panel_rect(
    panel: Panel,
    core: RECT,
    report: GlassUwpSurfaceReport,
    previous: Option<(RECT, RECT)>,
) -> Option<RECT> {
    if !valid_rect(core) {
        return None;
    }
    // Search has a dedicated flyout-sized HWND. Using its physical bounds also
    // keeps the search box and WebView aligned at non-100% DPI.
    if panel == Panel::Search {
        return Some(core);
    }
    let rect = RECT {
        left: report.left,
        top: report.top,
        right: report.right,
        bottom: report.bottom,
    };
    if report.visible != 0
        && valid_rect(rect)
        && rect.left >= core.left
        && rect.top >= core.top
        && rect.right <= core.right
        && rect.bottom <= core.bottom
    {
        Some(rect)
    } else {
        previous
            .filter(|(bounds, _)| *bounds == core)
            .map(|(_, rect)| rect)
    }
}

fn target_matches(hwnd: HWND, pid: u32) -> bool {
    if hwnd.0.is_null() || pid == 0 {
        return false;
    }
    let mut actual_pid = 0;
    let mut name = [0u16; 64];
    // SAFETY: Validate the report against the live window before reusing a handle.
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut actual_pid));
        let n = GetClassNameW(hwnd, &mut name);
        actual_pid == pid
            && n > 0
            && &name[..n as usize] == w!("Windows.UI.Core.CoreWindow").as_wide()
    }
}

fn visible(hwnd: HWND) -> bool {
    let mut cloaked = 0u32;
    // SAFETY: These queries don't mutate the target or depend on foreground focus.
    unsafe {
        IsWindowVisible(hwnd).as_bool()
            && !IsIconic(hwnd).as_bool()
            && (DwmGetWindowAttribute(
                hwnd,
                DWMWA_CLOAKED,
                (&mut cloaked as *mut u32).cast(),
                std::mem::size_of::<u32>() as u32,
            )
            .is_err()
                || cloaked == 0)
    }
}

// Start can give Search keyboard focus, uncloak it, and keep it open for
// typing. Only the Start panel is being presented in that state.
fn presented_panel(start_open: bool, search_open: bool, search_ready: bool) -> Option<Panel> {
    if start_open {
        Some(Panel::Start)
    } else if search_open && search_ready {
        Some(Panel::Search)
    } else {
        None
    }
}

// With glass disabled for Start there may be no report from the Start process.
// FindWindowEx includes immersive windows that EnumWindows can omit.
fn unreported_start_open() -> bool {
    let mut previous = HWND::default();
    for _ in 0..64 {
        // SAFETY: Only querying top-level CoreWindows and their process names.
        unsafe {
            let Ok(hwnd) = FindWindowExW(None, previous, w!("Windows.UI.Core.CoreWindow"), None)
            else {
                break;
            };
            if hwnd == previous || hwnd.0.is_null() {
                break;
            }
            previous = hwnd;
            if visible(hwnd)
                && crate::taskbar_glass::get_process_basename_for_hwnd(hwnd)
                    .is_some_and(|name| name.eq_ignore_ascii_case("StartMenuExperienceHost.exe"))
            {
                return true;
            }
        }
    }
    false
}

impl Flyout {
    fn notify(&self) {
        static MSG: OnceLock<u32> = OnceLock::new();
        if target_matches(self.target, self.pid) {
            // SAFETY: The registered message has no pointer arguments.
            unsafe {
                let msg =
                    *MSG.get_or_init(|| RegisterWindowMessageW(w!("ExplorerGlassUwpXamlSyncMsg")));
                if msg != 0 {
                    let _ = PostMessageW(self.target, msg, WPARAM(0), LPARAM(0));
                }
            }
        }
    }

    fn hide(&mut self) -> bool {
        if let Some(surf) = &self.surface {
            surf.hide_backdrop();
            let since = *self.hidden_since.get_or_insert_with(Instant::now);
            if since.elapsed() >= Duration::from_secs(UWP_IDLE_TEARDOWN_SECS) {
                self.teardown_surface();
                return true;
            }
        } else {
            self.hidden_since = None;
        }
        false
    }

    fn teardown_surface(&mut self) {
        if let Some(mut surf) = self.surface.take() {
            if let Some(ctx) = existing_shared_glass_ctx() {
                surf.detach(&ctx);
            }
            drop(surf);
        }
        self.style = None;
        self.hidden_since = None;
    }

    fn remaining_teardown_ms(&self) -> Option<u32> {
        self.surface.as_ref()?;
        let since = self.hidden_since?;
        let target = Duration::from_secs(UWP_IDLE_TEARDOWN_SECS);
        let rem = target.saturating_sub(since.elapsed());
        Some((rem.as_millis() as u32).clamp(250, UWP_IDLE_TEARDOWN_SECS as u32 * 1000))
    }

    fn backdrop(&self) -> u64 {
        self.surface
            .as_ref()
            .map(GlassSurface::backdrop_hwnd)
            .filter(|&hwnd| visible(hwnd))
            .map_or(0, |hwnd| hwnd.0 as u64)
    }

    fn update_target(&mut self, report: GlassUwpSurfaceReport) -> bool {
        // A busy report seqlock produces a zero snapshot. It is not a hide event.
        if report.seq != 0 {
            let hwnd = HWND(report.core_hwnd as *mut c_void);
            if self.target != hwnd || self.pid != report.pid {
                self.teardown_surface();
                *self = Self {
                    target: hwnd,
                    pid: report.pid,
                    ..Self::default()
                };
            }
            self.reported_visible = report.visible != 0;
        }
        if !target_matches(self.target, self.pid) {
            self.teardown_surface();
            *self = Self::default();
            return false;
        }
        visible(self.target)
    }

    fn sync(
        &mut self,
        panel: Panel,
        report: GlassUwpSurfaceReport,
        payload: &GlassLivePayload,
        style: &SurfaceStyle,
    ) {
        self.hidden_since = None;
        let mut core = RECT::default();
        // SAFETY: Querying physical bounds on a validated CoreWindow.
        if unsafe { GetWindowRect(self.target, &mut core) }.is_err() {
            self.hide();
            return;
        }
        let Some(rect) = panel_rect(panel, core, report, self.bounds) else {
            self.hide();
            return;
        };
        self.bounds = Some((core, rect));

        let Some(mut ctx) = shared_glass_ctx() else {
            return;
        };
        if let Some(surf) = &mut self.surface {
            surf.set_custom_frame_rect(Some(rect));
            let mut style_lost = false;
            if self.style != Some(*style) {
                match surf.apply_style(&ctx, style, None) {
                    Ok(()) => self.style = Some(*style),
                    Err(e) => {
                        style_lost = handle_glass_error(&e);
                    }
                }
            }
            if style_lost {
                self.teardown_surface();
                let Some(fresh_ctx) = shared_glass_ctx() else {
                    return;
                };
                ctx = fresh_ctx;
            } else {
                // Avoid SetWindowPos and a DComp commit on every timer tick. The
                // provider updates moving windows even when our own frame is fixed.
                match surf.ensure_z_order(&ctx) {
                    Ok(()) => return,
                    Err(e) => {
                        let lost = handle_glass_error(&e);
                        self.teardown_surface();
                        if lost {
                            let Some(fresh_ctx) = shared_glass_ctx() else {
                                return;
                            };
                            ctx = fresh_ctx;
                        }
                    }
                }
            }
        }
        match GlassSurface::attach_external_rect(
            &ctx,
            self.target,
            Some(rect),
            &payload.capability,
            style,
        ) {
            Ok(surf) => {
                self.surface = Some(surf);
                self.style = Some(*style);
            }
            Err(e) => {
                handle_glass_error(&e);
                self.surface = None;
                self.style = None;
            }
        }
    }
}

impl ShellGlass {
    fn sync(&mut self, opening: bool) -> u32 {
        let payload = current_glass_payload();
        let enabled = is_glass_mode_active();
        let start = enabled && payload.config.shell_surfaces.start_menu;
        let search = enabled && payload.config.shell_surfaces.search;
        if !start && !search {
            // A resident older Search DLL also needs the explicit stop signal.
            let stop = crate::safety::is_glass_disabled();
            publish_uwp_backdrops(0, if stop { u64::MAX } else { 0 });
            self.start.notify();
            self.search.notify();
            self.start.teardown_surface();
            self.search.teardown_surface();
            *self = Self::default();
            UWP_ANY_VISIBLE.store(false, Ordering::Release);
            UWP_ACTIVE_SURFACE_COUNT.store(0, Ordering::Release);
            if !enabled {
                // Defer dropping `SHARED_GFX_CTX` until queued Explorer/Taskbar detaches finish.
                schedule_idle_trim();
            } else {
                trim_shared_glass_ctx();
            }
            return 0;
        }

        // WinEvent can precede both mapping creation and the first UI-thread
        // report. Bound the retry period when neither host is visible yet.
        if opening {
            self.retry_until = Some(Instant::now() + Duration::from_secs(1));
        }
        let (start_report, search_report) = read_uwp_surface_reports().unwrap_or_default();
        let _dpi = DpiContextGuard::enter_pm_v2();
        let is_dark = cached_is_dark();
        let start_radius =
            effective_uwp_corner_radius(payload.config.corner_radius, start_report);
        let search_radius =
            effective_uwp_corner_radius(payload.config.corner_radius, search_report);
        let start_style = payload
            .config
            .shell_flyout_surface_style(is_dark, start_radius);
        let search_style = payload
            .config
            .shell_flyout_surface_style(is_dark, search_radius);
        let start_open = self.start.update_target(start_report);
        let search_open = self.search.update_target(search_report);
        let start_open =
            start_open || (search_open && self.start.target.0.is_null() && unreported_start_open());
        let shown = presented_panel(start_open, search_open, self.search.reported_visible);
        let show_start = start && shown == Some(Panel::Start);
        let show_search = search && shown == Some(Panel::Search);

        // Hide the outgoing host before doing any potentially slow DComp work
        // for its replacement. Never leave a Search-sized rectangle over Start.
        let mut did_teardown = false;
        if !show_search {
            did_teardown |= self.search.hide();
        }
        if !show_start {
            did_teardown |= self.start.hide();
        }
        let start_hwnd = if show_start {
            self.start
                .sync(Panel::Start, start_report, &payload, &start_style);
            self.start.backdrop()
        } else {
            0
        };
        let search_hwnd = if show_search {
            self.search
                .sync(Panel::Search, search_report, &payload, &search_style);
            self.search.backdrop()
        } else {
            0
        };
        // Older UWP builds can still be resident during an upgrade. Inhibit
        // their window-wide acrylic fallback while Search is only a key sink.
        let search_hwnd = if search && search_open && search_hwnd == 0 {
            u64::MAX
        } else {
            search_hwnd
        };
        let (start_changed, search_changed) = publish_uwp_backdrops(start_hwnd, search_hwnd);
        if start_changed {
            self.start.notify();
        }
        if search_changed {
            self.search.notify();
        }
        if !start {
            self.start.teardown_surface();
            self.start = Flyout::default();
            did_teardown = true;
        }
        if !search {
            self.search.teardown_surface();
            self.search = Flyout::default();
            did_teardown = true;
        }
        if did_teardown {
            trim_shared_glass_ctx();
        }

        let surf_count =
            usize::from(self.start.surface.is_some()) + usize::from(self.search.surface.is_some());
        UWP_ACTIVE_SURFACE_COUNT.store(surf_count, Ordering::Release);
        UWP_ANY_VISIBLE.store(show_start || show_search || start_open || search_open, Ordering::Release);

        if self.retry_until.is_some_and(|until| Instant::now() < until) {
            16
        } else if start_open || search_open {
            // Geometry events drive motion. This watchdog covers missed hide,
            // cloak and late XAML layout changes when there is no user input.
            80
        } else {
            // Arm a single dormant teardown wakeup for hidden surfaces; return 0 once cleaned.
            match (
                self.start.remaining_teardown_ms(),
                self.search.remaining_teardown_ms(),
            ) {
                (Some(a), Some(b)) => a.min(b),
                (Some(a), None) => a,
                (None, Some(b)) => b,
                (None, None) => 0,
            }
        }
    }
}

/// Returns the requested follow-up interval in milliseconds, or zero to stop.
pub fn sync_on_event_thread(opening: bool) -> Option<u32> {
    GLASS.with(|cell| {
        cell.try_borrow_mut()
            .ok()
            .map(|mut glass| glass.sync(opening))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    const CORE: RECT = RECT {
        left: 0,
        top: 0,
        right: 1366,
        bottom: 728,
    };
    const START: RECT = RECT {
        left: 0,
        top: 243,
        right: 376,
        bottom: 728,
    };

    #[test]
    fn start_wins_while_search_is_receiving_keystrokes() {
        // Observed sequence when opening Start, Search, Start on Windows 10.
        assert_eq!(presented_panel(true, true, true), Some(Panel::Start));
        assert_eq!(presented_panel(false, true, true), Some(Panel::Search));
        assert_eq!(presented_panel(true, true, true), Some(Panel::Start));
        assert_eq!(presented_panel(false, false, true), None);
    }

    #[test]
    fn wait_for_search_layout_and_ignore_late_reports_on_close() {
        assert_eq!(presented_panel(false, true, false), None);
        assert_eq!(presented_panel(true, true, false), Some(Panel::Start));
        assert_eq!(presented_panel(true, false, true), Some(Panel::Start));
        assert_eq!(presented_panel(false, false, false), None);
    }

    #[test]
    fn transient_layout_loss_preserves_start_only_on_its_own_monitor() {
        let cached = Some((CORE, START));
        let mut report = GlassUwpSurfaceReport::default();
        assert_eq!(panel_rect(Panel::Start, CORE, report, None), None);
        assert_eq!(panel_rect(Panel::Start, CORE, report, cached), Some(START));
        report.visible = 1;
        report.right = 5;
        assert_eq!(panel_rect(Panel::Start, CORE, report, cached), Some(START));
        let moved = RECT {
            left: -1366,
            right: 0,
            ..CORE
        };
        assert_eq!(panel_rect(Panel::Start, moved, report, cached), None);
    }

    #[test]
    fn late_start_report_replaces_cached_geometry() {
        let report = GlassUwpSurfaceReport {
            visible: 1,
            left: 0,
            top: 180,
            right: 448,
            bottom: 728,
            ..Default::default()
        };
        let resized = RECT {
            top: 180,
            right: 448,
            ..START
        };
        assert_eq!(
            panel_rect(Panel::Start, CORE, report, Some((CORE, START))),
            Some(resized)
        );
    }

    #[test]
    fn search_tracks_real_bounds_without_waiting_for_a_bitmap() {
        let core = RECT {
            left: -1000,
            top: 50,
            right: -216,
            bottom: 535,
        };
        assert_eq!(
            panel_rect(Panel::Search, core, Default::default(), None),
            Some(core)
        );
        assert_eq!(
            panel_rect(Panel::Search, RECT::default(), Default::default(), None),
            None
        );
    }

    #[test]
    fn test_effective_uwp_corner_radius_handshake_and_legacy_fallback() {
        let legacy = GlassUwpSurfaceReport::default();
        assert_eq!(effective_uwp_corner_radius(12.0, legacy), 0.0);

        let failed = GlassUwpSurfaceReport {
            clip_flags: explorer_tags_core::GLASS_UWP_CLIP_FAILED,
            clipped_radius_tenths: 120,
            ..Default::default()
        };
        assert_eq!(effective_uwp_corner_radius(12.0, failed), 0.0);

        let applied = GlassUwpSurfaceReport {
            clip_flags: explorer_tags_core::GLASS_UWP_CLIP_APPLIED,
            clipped_radius_tenths: 120,
            ..Default::default()
        };
        assert_eq!(effective_uwp_corner_radius(12.0, applied), 12.0);
        assert_eq!(effective_uwp_corner_radius(0.0, applied), 0.0);

        let mismatch = GlassUwpSurfaceReport {
            clip_flags: explorer_tags_core::GLASS_UWP_CLIP_APPLIED,
            clipped_radius_tenths: 40,
            ..Default::default()
        };
        assert_eq!(effective_uwp_corner_radius(12.0, mismatch), 0.0);
    }
}
