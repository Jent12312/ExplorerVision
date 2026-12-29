use std::sync::Once;

use explorer_glass_dwm::DwmBackendCapability;
use windows::core::{w, Interface};
use windows::Win32::Foundation::{BOOL, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_COLOR_F, D2D1_GRADIENT_STOP, D2D_POINT_2F, D2D_RECT_F,
};
use windows::Win32::Graphics::Direct2D::{
    ID2D1GradientStopCollection, ID2D1LinearGradientBrush, ID2D1SolidColorBrush,
    D2D1_BUFFER_PRECISION, D2D1_COLOR_INTERPOLATION_MODE_PREMULTIPLIED, D2D1_COLOR_SPACE_SRGB,
    D2D1_EXTEND_MODE_CLAMP, D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES, D2D1_ROUNDED_RECT,
};
use windows::Win32::Graphics::DirectComposition::{
    IDCompositionAnimation, IDCompositionRectangleClip, IDCompositionScaleTransform,
    IDCompositionSurface, IDCompositionTarget, IDCompositionVisual2, IDCompositionVisual3,
};
use windows::Win32::Graphics::Dwm::{
    DwmEnableBlurBehindWindow, DwmExtendFrameIntoClientArea, DwmFlush, DwmGetWindowAttribute,
    DwmSetWindowAttribute, DWM_BB_BLURREGION, DWM_BB_ENABLE, DWM_BLURBEHIND, DWMWA_CLOAKED,
    DWMWA_EXCLUDED_FROM_PEEK, DWMWA_EXTENDED_FRAME_BOUNDS,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM,
};
use windows::Win32::Graphics::Gdi::{CreateRectRgn, DeleteObject, PatBlt, BLACKNESS, HDC, HRGN};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect, GetWindow, GetWindowLongPtrW,
    GetWindowRect, IsIconic, IsWindow, IsWindowVisible, IsZoomed, RegisterClassExW,
    SetWindowLongPtrW, SetWindowPos, ShowWindow, GWL_EXSTYLE, GW_HWNDNEXT, HTTRANSPARENT,
    HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOCOPYBITS, SWP_NOMOVE, SWP_NOSENDCHANGING, SWP_NOSIZE,
    SWP_NOZORDER, SWP_SHOWWINDOW, SW_HIDE, WM_ERASEBKGND, WM_NCHITTEST, WNDCLASSEXW, WS_DISABLED,
    WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
    WS_VISIBLE,
};

use crate::backdrop::{create_backdrop_provider, BackdropProvider};
use crate::config::{HighlightEdge, NoisePattern, SurfaceStyle, TintSpec};
use crate::geometry::{effective_corner_radius_px, is_thread_per_monitor_v2, DpiContextGuard};
use crate::graphics::{GlassError, GlassGraphicsContext, SHARED_NOISE_TILE_DIM};

static HOST_CLASS_ONCE: Once = Once::new();

/// Computes the `(cols, rows)` visual grid needed to tile a `tile_dim × tile_dim` noise surface over `(cw, ch)`.
pub fn compute_noise_grid_dims(cw: u32, ch: u32, tile_dim: u32) -> (u32, u32) {
    let td = tile_dim.max(1);
    (cw.max(1).div_ceil(td), ch.max(1).div_ceil(td))
}

/// Returns whether a maximized (`IsZoomed`) window should drop its corner radius to `0`.
/// Flyouts and UWP `ExternalComposited` surfaces keep their corner radius even if their host
/// `CoreWindow` spans the work area.
pub fn should_zero_corner_radius_on_zoom(mode: TargetTransparencyMode) -> bool {
    !matches!(
        mode,
        TargetTransparencyMode::ExternalComposited | TargetTransparencyMode::FlyoutAlpha
    )
}

unsafe extern "system" fn backdrop_host_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_NCHITTEST {
        return LRESULT(HTTRANSPARENT as isize);
    }
    if msg == WM_ERASEBKGND && wparam.0 != 0 {
        let mut rc = RECT::default();
        // SAFETY: Clearing companion backdrop host window client area to (0,0,0,0) BLACKNESS on erase.
        unsafe {
            if GetClientRect(hwnd, &mut rc).is_ok() {
                let _ = PatBlt(
                    HDC(wparam.0 as *mut _),
                    0,
                    0,
                    rc.right - rc.left,
                    rc.bottom - rc.top,
                    BLACKNESS,
                );
            }
        }
        return LRESULT(1);
    }
    // SAFETY: Standard Win32 default message processing for companion backdrop host window.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

fn ensure_backdrop_host_class() {
    HOST_CLASS_ONCE.call_once(|| {
        // SAFETY: Registering a process-wide click-through WNDCLASSEXW once.
        unsafe {
            let hinst = GetModuleHandleW(None).unwrap_or_default();
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(backdrop_host_wndproc),
                hInstance: hinst.into(),
                lpszClassName: w!("ExplorerGlassBackdropHost"),
                ..Default::default()
            };
            let _ = RegisterClassExW(&wc);
        }
    });
}

fn query_hwnd_band(hwnd: HWND) -> u32 {
    if hwnd.0.is_null() {
        return 0;
    }
    type FnGetWindowBand = unsafe extern "system" fn(HWND, *mut u32) -> BOOL;
    // SAFETY: Dynamically resolving `user32!GetWindowBand` and querying the window's Z-band.
    unsafe {
        let Ok(user32) = GetModuleHandleW(w!("user32.dll")) else {
            return 0;
        };
        let Some(p_get) = GetProcAddress(user32, windows::core::s!("GetWindowBand")) else {
            return 0;
        };
        let get_band = std::mem::transmute::<unsafe extern "system" fn() -> isize, FnGetWindowBand>(p_get);
        let mut band = 0u32;
        if get_band(hwnd, &mut band).as_bool() {
            band
        } else {
            0
        }
    }
}

fn is_hwnd_cloaked(hwnd: HWND) -> bool {
    if hwnd.0.is_null() {
        return false;
    }
    let mut cloaked = 0u32;
    // SAFETY: Querying DWM cloak state for a live HWND.
    let hr = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            &mut cloaked as *mut u32 as *mut _,
            std::mem::size_of::<u32>() as u32,
        )
    };
    hr.is_ok() && cloaked != 0
}

fn is_target_render_visible(hwnd: HWND, mode: TargetTransparencyMode) -> bool {
    // SAFETY: Querying Win32 visibility and iconic state for `hwnd`.
    let base_vis = unsafe { IsWindowVisible(hwnd).as_bool() && !IsIconic(hwnd).as_bool() };
    if !base_vis {
        return false;
    }
    if matches!(
        mode,
        TargetTransparencyMode::FlyoutAlpha | TargetTransparencyMode::ExternalComposited
    ) {
        return !is_hwnd_cloaked(hwnd);
    }
    true
}

// Windows 10 keeps an auxiliary Search CoreWindow around for typing in Start.
// The shell cloaks other windows in its Search band independently of that
// CoreWindow. Use our ordinary topmost host below the immersive bands instead.
const ZBID_IMMERSIVE_SEARCH: u32 = 13;

fn use_target_band(band: u32) -> bool {
    band > 1 && band != ZBID_IMMERSIVE_SEARCH
}

#[test]
fn search_host_stays_out_of_the_cloaked_band() {
    assert!(!use_target_band(13));
    assert!(use_target_band(6)); // Start
    assert!(!use_target_band(1)); // desktop
}

#[test]
fn test_compute_noise_grid_dims() {
    assert_eq!(compute_noise_grid_dims(1920, 40, 512), (4, 1));
    assert_eq!(compute_noise_grid_dims(1920, 1080, 512), (4, 3));
    assert_eq!(compute_noise_grid_dims(512, 512, 512), (1, 1));
    assert_eq!(compute_noise_grid_dims(1, 1, 512), (1, 1));
}

#[test]
fn test_flyout_and_external_keep_corner_radius_when_zoomed() {
    assert!(!should_zero_corner_radius_on_zoom(
        TargetTransparencyMode::ExternalComposited
    ));
    assert!(!should_zero_corner_radius_on_zoom(
        TargetTransparencyMode::FlyoutAlpha
    ));
    assert!(should_zero_corner_radius_on_zoom(
        TargetTransparencyMode::BlurBehindAlpha
    ));
}

#[test]
fn test_rim_corner_surface_size_handles_hidpi_max_radius() {
    // 24 DIP at 150% DPI = 36 px, at 200% DPI = 48 px — neither must clip at 32 px.
    assert_eq!(rim_corner_surface_size(36.0), 38);
    assert_eq!(rim_corner_surface_size(48.0), 50);
    assert_eq!(rim_corner_surface_size(8.0), 10);
    assert_eq!(rim_corner_surface_size(1.0), 4);
    assert_eq!(rim_corner_surface_size(80.0), 64);
}

fn create_backdrop_host_window(
    frame_rc: RECT,
    target_hwnd: HWND,
    visible: bool,
) -> Result<(HWND, bool), GlassError> {
    let _dpi = DpiContextGuard::enter_pm_v2();
    ensure_backdrop_host_class();
    let fw = (frame_rc.right - frame_rc.left).max(1);
    let fh = (frame_rc.bottom - frame_rc.top).max(1);
    let style = if visible {
        WS_POPUP | WS_VISIBLE | WS_DISABLED
    } else {
        WS_POPUP | WS_DISABLED
    };
    let target_band = query_hwnd_band(target_hwnd);
    // SAFETY: Creating an unowned, non-activating, click-through backdrop window without WS_EX_NOREDIRECTIONBITMAP,
    // matching `target_hwnd` topmost/Z-band if present, positioning behind `target_hwnd` (or HWND_TOPMOST when
    // cross-band), extending DWM frame, marking DWMWA_EXCLUDED_FROM_PEEK, and flushing DWM before DComp attach.
    let (hwnd, cross_band_topmost) = unsafe {
        let is_topmost =
            (GetWindowLongPtrW(target_hwnd, GWL_EXSTYLE) & (WS_EX_TOPMOST.0 as isize)) != 0;
        let mut ex_style = WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT;
        if is_topmost || target_band > 1 {
            ex_style |= WS_EX_TOPMOST;
        }
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        type FnCreateWindowInBand = unsafe extern "system" fn(
            u32,
            windows::core::PCWSTR,
            windows::core::PCWSTR,
            u32,
            i32,
            i32,
            i32,
            i32,
            HWND,
            windows::Win32::UI::WindowsAndMessaging::HMENU,
            windows::Win32::Foundation::HINSTANCE,
            *const std::ffi::c_void,
            u32,
        ) -> HWND;
        let mut create_in_band_fn: Option<FnCreateWindowInBand> = None;
        if use_target_band(target_band) {
            if let Ok(user32) = GetModuleHandleW(w!("user32.dll")) {
                if let Some(p_create) = GetProcAddress(user32, windows::core::s!("CreateWindowInBand")) {
                    create_in_band_fn = Some(std::mem::transmute::<
                        unsafe extern "system" fn() -> isize,
                        FnCreateWindowInBand,
                    >(p_create));
                }
            }
        }
        let hwnd = if let Some(create_in_band) = create_in_band_fn {
            let h = create_in_band(
                ex_style.0,
                w!("ExplorerGlassBackdropHost"),
                w!(""),
                style.0,
                frame_rc.left,
                frame_rc.top,
                fw,
                fh,
                HWND::default(),
                windows::Win32::UI::WindowsAndMessaging::HMENU::default(),
                hinst.into(),
                std::ptr::null(),
                target_band,
            );
            if !h.0.is_null() {
                h
            } else {
                CreateWindowExW(
                    ex_style,
                    w!("ExplorerGlassBackdropHost"),
                    w!(""),
                    style,
                    frame_rc.left,
                    frame_rc.top,
                    fw,
                    fh,
                    None,
                    None,
                    hinst,
                    None,
                )?
            }
        } else {
            CreateWindowExW(
                ex_style,
                w!("ExplorerGlassBackdropHost"),
                w!(""),
                style,
                frame_rc.left,
                frame_rc.top,
                fw,
                fh,
                None,
                None,
                hinst,
                None,
            )?
        };
        let bd_band = query_hwnd_band(hwnd);
        let cross_band_topmost = target_band > 1 && (bd_band == 0 || bd_band < target_band);
        let insert_after = if cross_band_topmost {
            HWND_TOPMOST
        } else {
            target_hwnd
        };
        let _ = SetWindowPos(
            hwnd,
            insert_after,
            frame_rc.left,
            frame_rc.top,
            fw,
            fh,
            SWP_NOACTIVATE | SWP_NOCOPYBITS | SWP_NOSENDCHANGING,
        );
        let margins = MARGINS {
            cxLeftWidth: -1,
            cxRightWidth: -1,
            cyTopHeight: -1,
            cyBottomHeight: -1,
        };
        let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);
        let excluded = BOOL(1);
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_EXCLUDED_FROM_PEEK,
            &excluded as *const BOOL as *const _,
            std::mem::size_of::<BOOL>() as u32,
        );
        let _ = DwmFlush();
        (hwnd, cross_band_topmost)
    };
    Ok((hwnd, cross_band_topmost))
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
    pv_data: *mut std::ffi::c_void,
    cb_data: usize,
}

const WCA_ACCENT_POLICY: u32 = 19;
const ACCENT_DISABLED: u32 = 0;
const ACCENT_ENABLE_TRANSPARENTGRADIENT: u32 = 2;

pub(crate) fn rim_corner_surface_size(effective_radius_px: f32) -> u32 {
    (effective_radius_px.ceil() as u32 + 2).clamp(4, 64)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetTransparencyMode {
    BlurBehindAlpha,
    TaskbarTransparentGradient,
    FlyoutAlpha,
    ExternalComposited,
}

fn set_window_accent_policy(hwnd: HWND, accent_state: u32, accent_flags: u32, gradient_color: u32) {
    type FnSetWca = unsafe extern "system" fn(HWND, *mut WindowCompositionAttribData) -> BOOL;
    // SAFETY: Dynamically resolving user32!SetWindowCompositionAttribute and invoking it with valid stack structs.
    unsafe {
        let Ok(user32) = GetModuleHandleW(w!("user32.dll")) else {
            return;
        };
        let Some(proc) = GetProcAddress(user32, windows::core::s!("SetWindowCompositionAttribute"))
        else {
            return;
        };
        let set_wca: FnSetWca = std::mem::transmute(proc);
        let mut policy = AccentPolicy {
            accent_state,
            accent_flags,
            gradient_color,
            animation_id: 0,
        };
        let mut data = WindowCompositionAttribData {
            attrib: WCA_ACCENT_POLICY,
            pv_data: &mut policy as *mut AccentPolicy as *mut std::ffi::c_void,
            cb_data: std::mem::size_of::<AccentPolicy>(),
        };
        let _ = set_wca(hwnd, &mut data);
    }
}

pub fn enable_target_per_pixel_alpha(target_hwnd: HWND) {
    if target_hwnd.0.is_null() {
        return;
    }
    // SAFETY: Stripping WS_EX_LAYERED, clearing negative DwmExtendFrameIntoClientArea (which otherwise paints an
    // opaque Win10 frame sheet over the client area), disabling any accent policy, and enabling GLFW-style
    // DwmEnableBlurBehindWindow(CreateRectRgn(0,0,-1,-1)) for true per-pixel alpha transparency.
    unsafe {
        if !IsWindow(target_hwnd).as_bool() {
            return;
        }
        let ex = GetWindowLongPtrW(target_hwnd, GWL_EXSTYLE);
        let layered = WS_EX_LAYERED.0 as isize;
        if (ex & layered) != 0 {
            let _ = SetWindowLongPtrW(target_hwnd, GWL_EXSTYLE, ex & !layered);
        }

        let zero_margins = MARGINS {
            cxLeftWidth: 0,
            cxRightWidth: 0,
            cyTopHeight: 0,
            cyBottomHeight: 0,
        };
        let _ = DwmExtendFrameIntoClientArea(target_hwnd, &zero_margins);
        set_window_accent_policy(target_hwnd, ACCENT_DISABLED, 0, 0);

        let hrgn = CreateRectRgn(0, 0, -1, -1);
        let bb = DWM_BLURBEHIND {
            dwFlags: DWM_BB_ENABLE | DWM_BB_BLURREGION,
            fEnable: BOOL(1),
            hRgnBlur: hrgn,
            fTransitionOnMaximized: BOOL(0),
        };
        let _ = DwmEnableBlurBehindWindow(target_hwnd, &bb);
        if !hrgn.is_invalid() {
            let _ = DeleteObject(hrgn);
        }
    }
}

pub fn disable_target_per_pixel_alpha(target_hwnd: HWND) {
    if target_hwnd.0.is_null() {
        return;
    }
    // SAFETY: Restoring DWM blur-behind, accent policy, and extended frame margins on `target_hwnd`.
    unsafe {
        if !IsWindow(target_hwnd).as_bool() {
            return;
        }
        let bb = DWM_BLURBEHIND {
            dwFlags: DWM_BB_ENABLE,
            fEnable: BOOL(0),
            hRgnBlur: HRGN::default(),
            fTransitionOnMaximized: BOOL(0),
        };
        let _ = DwmEnableBlurBehindWindow(target_hwnd, &bb);
        set_window_accent_policy(target_hwnd, ACCENT_DISABLED, 0, 0);
        let margins = MARGINS {
            cxLeftWidth: 0,
            cxRightWidth: 0,
            cyTopHeight: 0,
            cyBottomHeight: 0,
        };
        let _ = DwmExtendFrameIntoClientArea(target_hwnd, &margins);
    }
}

pub fn enable_taskbar_transparent_accent(target_hwnd: HWND) {
    if target_hwnd.0.is_null() {
        return;
    }
    // SAFETY: Checking HWND validity and applying fully transparent gradient accent (alpha=0) so Win10 Taskbar chrome renders cleanly over our DComp backdrop.
    unsafe {
        if !IsWindow(target_hwnd).as_bool() {
            return;
        }
    }
    set_window_accent_policy(target_hwnd, ACCENT_ENABLE_TRANSPARENTGRADIENT, 2, 0x0000_0000);
}

pub fn restore_taskbar_native_accent(target_hwnd: HWND) {
    if target_hwnd.0.is_null() {
        return;
    }
    // SAFETY: Drop our override, then ask Explorer to recompute the taskbar
    // material using the current theme, accent and system transparency setting.
    unsafe {
        if !IsWindow(target_hwnd).as_bool() {
            return;
        }
    }
    set_window_accent_policy(target_hwnd, ACCENT_DISABLED, 0, 0);
    // SAFETY: Asynchronous notification contains no pointers. By the time it
    // runs the glass subclass has finished detaching on this same UI thread.
    unsafe {
        use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_DWMCOMPOSITIONCHANGED};
        let _ = PostMessageW(target_hwnd, WM_DWMCOMPOSITIONCHANGED, WPARAM(0), LPARAM(0));
    }
}

fn query_visible_frame_and_insets(target_hwnd: HWND, is_taskbar: bool) -> (RECT, i32, i32) {
    let _dpi = DpiContextGuard::enter_pm_v2();
    let mut win_rc = RECT::default();
    let mut frame_rc = RECT::default();
    // SAFETY: Querying target window outer bounds and DWM extended frame bounds under PMv2 DPI context.
    unsafe {
        let _ = GetWindowRect(target_hwnd, &mut win_rc);
        if is_taskbar {
            return (win_rc, 0, 0);
        }
        if DwmGetWindowAttribute(
            target_hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut frame_rc as *mut RECT as *mut _,
            std::mem::size_of::<RECT>() as u32,
        )
        .is_err()
        {
            frame_rc = win_rc;
        }
    }
    let inset_x = frame_rc.left - win_rc.left;
    let inset_y = frame_rc.top - win_rc.top;
    if inset_x.abs() > 32 || inset_y.abs() > 32 {
        return (win_rc, 0, 0);
    }
    (frame_rc, inset_x, inset_y)
}

fn compute_target_corner_radius_px(
    hwnd: HWND,
    corner_radius_dip: f32,
    mode: TargetTransparencyMode,
) -> f32 {
    // SAFETY: Querying maximized state and per-window DPI for `hwnd`.
    let (is_zoomed, dpi) = unsafe {
        if !IsWindow(hwnd).as_bool() {
            (false, 96u32)
        } else {
            let zoomed = should_zero_corner_radius_on_zoom(mode) && IsZoomed(hwnd).as_bool();
            let d = GetDpiForWindow(hwnd);
            (zoomed, if d == 0 { 96 } else { d })
        }
    };
    effective_corner_radius_px(corner_radius_dip, dpi, is_zoomed)
}

#[derive(Clone, Copy)]
enum CornerQuad {
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

struct RimEdgeVisual {
    visual: IDCompositionVisual2,
    scale: IDCompositionScaleTransform,
    surface: IDCompositionSurface,
}

/// Compact 9-slice / edge-strip rim group keeping total rim VRAM under 16 KB per window
/// (4 tiny `cap×cap` corner surfaces + 4 `1×1` scaled edge strips) with zero reallocations on resize.
struct RimVisualGroup {
    edges: [RimEdgeVisual; 4], // [Top, Bottom, Left, Right]
    corners: [IDCompositionVisual2; 4], // [TL, TR, BL, BR]
    corner_surfaces: [Option<IDCompositionSurface>; 4],
    corner_cap: u32,
    paint_key: Option<(i32, bool, u8, u32)>,
    last_layout: Option<(u32, u32, u32, bool, u8, u32)>,
}

impl RimVisualGroup {
    fn new(ctx: &GlassGraphicsContext, parent: &IDCompositionVisual3) -> Result<Self, GlassError> {
        let dev = ctx.desktop_device();
        // SAFETY: Creating 4 1x1 edge visuals with scale transforms and 4 corner visuals under `parent`.
        unsafe {
            let make_edge = || -> windows::core::Result<RimEdgeVisual> {
                let visual: IDCompositionVisual2 = dev.CreateVisual()?;
                let scale = dev.CreateScaleTransform()?;
                let surface = dev.CreateSurface(
                    1,
                    1,
                    DXGI_FORMAT_B8G8R8A8_UNORM,
                    DXGI_ALPHA_MODE_PREMULTIPLIED,
                )?;
                visual.SetTransform(&scale)?;
                scale.SetScaleX2(0.0)?;
                scale.SetScaleY2(0.0)?;
                parent.AddVisual(&visual, false, None)?;
                Ok(RimEdgeVisual {
                    visual,
                    scale,
                    surface,
                })
            };
            let edges = [make_edge()?, make_edge()?, make_edge()?, make_edge()?];
            let make_corner = || -> windows::core::Result<IDCompositionVisual2> {
                let visual: IDCompositionVisual2 = dev.CreateVisual()?;
                parent.AddVisual(&visual, false, None)?;
                Ok(visual)
            };
            let corners = [
                make_corner()?,
                make_corner()?,
                make_corner()?,
                make_corner()?,
            ];
            Ok(Self {
                edges,
                corners,
                corner_surfaces: [None, None, None, None],
                corner_cap: 0,
                paint_key: None,
                last_layout: None,
            })
        }
    }

    fn blend_over(base: D2D1_COLOR_F, over: D2D1_COLOR_F) -> D2D1_COLOR_F {
        let oa = over.a.clamp(0.0, 1.0);
        let ba = base.a.clamp(0.0, 1.0);
        let out_a = oa + ba * (1.0 - oa);
        if out_a <= 1e-5 {
            return D2D1_COLOR_F {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 0.0,
            };
        }
        let r = (over.r * oa + base.r * ba * (1.0 - oa)) / out_a;
        let g = (over.g * oa + base.g * ba * (1.0 - oa)) / out_a;
        let b = (over.b * oa + base.b * ba * (1.0 - oa)) / out_a;
        D2D1_COLOR_F { r, g, b, a: out_a }
    }

    fn paint_1x1(
        ctx: &GlassGraphicsContext,
        surf: &IDCompositionSurface,
        color: D2D1_COLOR_F,
    ) -> Result<(), GlassError> {
        let premul = D2D1_COLOR_F {
            r: color.r * color.a,
            g: color.g * color.a,
            b: color.b * color.a,
            a: color.a,
        };
        ctx.draw_surface(surf, |dc| {
            // SAFETY: Inside active D2D1 BeginDraw/EndDraw transaction on 1x1 rim strip surface.
            unsafe {
                dc.Clear(Some(&premul));
            }
            Ok(())
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_corner_surface(
        ctx: &GlassGraphicsContext,
        surf: &IDCompositionSurface,
        cap: u32,
        quad: CornerQuad,
        r: f32,
        base_color: D2D1_COLOR_F,
        hl_edge: HighlightEdge,
        hl_op: f32,
    ) -> Result<(), GlassError> {
        let cap_f = cap as f32;
        let full = cap_f * 2.0;
        let (dx, dy) = match quad {
            CornerQuad::TopLeft => (0.0, 0.0),
            CornerQuad::TopRight => (-cap_f, 0.0),
            CornerQuad::BottomLeft => (0.0, -cap_f),
            CornerQuad::BottomRight => (-cap_f, -cap_f),
        };
        let rounded = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: dx + 0.5,
                top: dy + 0.5,
                right: dx + full - 0.5,
                bottom: dy + full - 0.5,
            },
            radiusX: r,
            radiusY: r,
        };

        ctx.draw_surface(surf, |dc| {
            // SAFETY: Inside active D2D1 BeginDraw/EndDraw transaction on a tiny `cap×cap` corner surface.
            unsafe {
                dc.Clear(Some(&D2D1_COLOR_F {
                    r: 0.0,
                    g: 0.0,
                    b: 0.0,
                    a: 0.0,
                }));
                let base_brush: ID2D1SolidColorBrush =
                    dc.CreateSolidColorBrush(&base_color, None)?;
                dc.DrawRoundedRectangle(&rounded, &base_brush, 1.0, None);

                if hl_op > 0.001
                    && hl_edge == HighlightEdge::Top
                    && matches!(quad, CornerQuad::TopLeft | CornerQuad::TopRight)
                {
                    let fade_y = (r + 2.0).max(4.0);
                    let stops = [
                        D2D1_GRADIENT_STOP {
                            position: 0.0,
                            color: D2D1_COLOR_F {
                                r: 1.0,
                                g: 1.0,
                                b: 1.0,
                                a: hl_op,
                            },
                        },
                        D2D1_GRADIENT_STOP {
                            position: 1.0,
                            color: D2D1_COLOR_F {
                                r: 1.0,
                                g: 1.0,
                                b: 1.0,
                                a: 0.0,
                            },
                        },
                    ];
                    let stop_col: ID2D1GradientStopCollection = dc
                        .CreateGradientStopCollection(
                            &stops,
                            D2D1_COLOR_SPACE_SRGB,
                            D2D1_COLOR_SPACE_SRGB,
                            D2D1_BUFFER_PRECISION(1),
                            D2D1_EXTEND_MODE_CLAMP,
                            D2D1_COLOR_INTERPOLATION_MODE_PREMULTIPLIED,
                        )?
                        .into();
                    let grad_props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                        startPoint: D2D_POINT_2F { x: 0.0, y: 0.0 },
                        endPoint: D2D_POINT_2F { x: 0.0, y: fade_y },
                    };
                    let grad_brush: ID2D1LinearGradientBrush =
                        dc.CreateLinearGradientBrush(&grad_props, None, &stop_col)?;
                    dc.DrawRoundedRectangle(&rounded, &grad_brush, 1.0, None);
                }
            }
            Ok(())
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn update_style_and_layout(
        &mut self,
        ctx: &GlassGraphicsContext,
        cw: u32,
        ch: u32,
        effective_radius_px: f32,
        is_dark: bool,
        hl_edge: HighlightEdge,
        hl_op: f32,
    ) -> Result<(), GlassError> {
        let r_tenths = (effective_radius_px * 10.0).round() as i32;
        let edge_id = match hl_edge {
            HighlightEdge::Top => 1u8,
            HighlightEdge::Bottom => 2u8,
            HighlightEdge::Left => 3u8,
            HighlightEdge::Right => 4u8,
            HighlightEdge::None => 0u8,
        };
        let hl_milli = (hl_op * 1000.0).round() as u32;
        let pkey = (r_tenths, is_dark, edge_id, hl_milli);
        let rounded_mode = (effective_radius_px - 0.5) > 0.5;

        if self.paint_key != Some(pkey) {
            if rounded_mode {
                let r = (effective_radius_px - 0.5).max(0.5);
                let cap = rim_corner_surface_size(effective_radius_px);
                let base_color = if is_dark {
                    D2D1_COLOR_F {
                        r: 1.0,
                        g: 1.0,
                        b: 1.0,
                        a: 0.14,
                    }
                } else {
                    D2D1_COLOR_F {
                        r: 0.0,
                        g: 0.0,
                        b: 0.0,
                        a: 0.12,
                    }
                };
                let white_hl = |a: f32| D2D1_COLOR_F {
                    r: 1.0,
                    g: 1.0,
                    b: 1.0,
                    a,
                };
                let top_hl_alpha = if hl_op > 0.001 && hl_edge == HighlightEdge::Top {
                    let fade_y = (r + 2.0).max(4.0);
                    hl_op * (1.0 - (0.5 / fade_y)).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let top_col = if top_hl_alpha > 0.0 {
                    Self::blend_over(base_color, white_hl(top_hl_alpha))
                } else {
                    base_color
                };
                let bot_col = if hl_op > 0.001 && hl_edge == HighlightEdge::Bottom {
                    Self::blend_over(base_color, white_hl(hl_op))
                } else {
                    base_color
                };
                let left_col = if hl_op > 0.001 && hl_edge == HighlightEdge::Left {
                    Self::blend_over(base_color, white_hl(hl_op))
                } else {
                    base_color
                };
                let right_col = if hl_op > 0.001 && hl_edge == HighlightEdge::Right {
                    Self::blend_over(base_color, white_hl(hl_op))
                } else {
                    base_color
                };
                let edge_colors = [top_col, bot_col, left_col, right_col];
                for (i, col) in edge_colors.iter().enumerate() {
                    Self::paint_1x1(ctx, &self.edges[i].surface, *col)?;
                    // SAFETY: Binding painted 1x1 edge surface to its visual.
                    unsafe {
                        self.edges[i].visual.SetContent(&self.edges[i].surface)?;
                    }
                }

                let quads = [
                    CornerQuad::TopLeft,
                    CornerQuad::TopRight,
                    CornerQuad::BottomLeft,
                    CornerQuad::BottomRight,
                ];
                for (i, quad) in quads.into_iter().enumerate() {
                    if self.corner_surfaces[i].is_none() || self.corner_cap != cap {
                        // SAFETY: Creating a tiny `cap×cap` DComp surface for rounded rim corner.
                        let surf = unsafe {
                            ctx.desktop_device().CreateSurface(
                                cap,
                                cap,
                                DXGI_FORMAT_B8G8R8A8_UNORM,
                                DXGI_ALPHA_MODE_PREMULTIPLIED,
                            )?
                        };
                        // SAFETY: Binding corner surface to its visual.
                        unsafe {
                            self.corners[i].SetContent(&surf)?;
                        }
                        self.corner_surfaces[i] = Some(surf);
                    }
                    if let Some(surf) = &self.corner_surfaces[i] {
                        Self::paint_corner_surface(
                            ctx, surf, cap, quad, r, base_color, hl_edge, hl_op,
                        )?;
                    }
                }
                self.corner_cap = cap;
            } else {
                // Non-rounded mode (taskbar, maximized window, corner_radius = 0):
                // drop corner surfaces completely and keep only the single 1px highlight edge strip.
                for i in 0..4 {
                    if self.corner_surfaces[i].is_some() {
                        // SAFETY: Detaching unused corner surface so DXGI reclaims its memory.
                        unsafe {
                            let _ = self.corners[i].SetContent(None);
                        }
                        self.corner_surfaces[i] = None;
                    }
                }
                self.corner_cap = 0;

                let active_edge_idx = if hl_op > 0.001 {
                    match hl_edge {
                        HighlightEdge::Top => Some(0usize),
                        HighlightEdge::Bottom => Some(1usize),
                        HighlightEdge::Left => Some(2usize),
                        HighlightEdge::Right => Some(3usize),
                        HighlightEdge::None => None,
                    }
                } else {
                    None
                };

                let hl_color = if is_dark {
                    D2D1_COLOR_F {
                        r: 1.0,
                        g: 1.0,
                        b: 1.0,
                        a: hl_op,
                    }
                } else {
                    D2D1_COLOR_F {
                        r: 0.08,
                        g: 0.10,
                        b: 0.14,
                        a: (hl_op * 0.65).min(0.28),
                    }
                };
                for i in 0..4 {
                    if active_edge_idx == Some(i) {
                        Self::paint_1x1(ctx, &self.edges[i].surface, hl_color)?;
                        // SAFETY: Binding single active 1x1 highlight edge surface.
                        unsafe {
                            self.edges[i].visual.SetContent(&self.edges[i].surface)?;
                        }
                    } else {
                        // SAFETY: Detaching inactive edge strip.
                        unsafe {
                            let _ = self.edges[i].visual.SetContent(None);
                        }
                    }
                }
            }
            self.paint_key = Some(pkey);
            self.last_layout = None;
        }

        self.layout(cw, ch, rounded_mode, edge_id, hl_milli)
    }

    fn layout(
        &mut self,
        cw: u32,
        ch: u32,
        rounded_mode: bool,
        edge_id: u8,
        hl_milli: u32,
    ) -> Result<(), GlassError> {
        let cap = if rounded_mode { self.corner_cap } else { 0 };
        let lkey = (cw, ch, cap, rounded_mode, edge_id, hl_milli);
        if self.last_layout == Some(lkey) {
            return Ok(());
        }

        let w = cw.max(1) as f32;
        let h = ch.max(1) as f32;

        // SAFETY: Updating offsets and scale transforms on live DComp rim visuals (0 surface allocs).
        unsafe {
            if rounded_mode && cap > 0 {
                let cap_f = cap as f32;
                let span_w = (w - cap_f * 2.0).max(0.0);
                let span_h = (h - cap_f * 2.0).max(0.0);

                // Corners: TL, TR, BL, BR
                self.corners[0].SetOffsetX2(0.0)?;
                self.corners[0].SetOffsetY2(0.0)?;
                self.corners[1].SetOffsetX2((w - cap_f).max(0.0))?;
                self.corners[1].SetOffsetY2(0.0)?;
                self.corners[2].SetOffsetX2(0.0)?;
                self.corners[2].SetOffsetY2((h - cap_f).max(0.0))?;
                self.corners[3].SetOffsetX2((w - cap_f).max(0.0))?;
                self.corners[3].SetOffsetY2((h - cap_f).max(0.0))?;

                // Top edge
                self.edges[0].visual.SetOffsetX2(cap_f)?;
                self.edges[0].visual.SetOffsetY2(0.0)?;
                self.edges[0].scale.SetScaleX2(span_w)?;
                self.edges[0].scale.SetScaleY2(if span_w > 0.0 { 1.0 } else { 0.0 })?;

                // Bottom edge
                self.edges[1].visual.SetOffsetX2(cap_f)?;
                self.edges[1].visual.SetOffsetY2((h - 1.0).max(0.0))?;
                self.edges[1].scale.SetScaleX2(span_w)?;
                self.edges[1].scale.SetScaleY2(if span_w > 0.0 { 1.0 } else { 0.0 })?;

                // Left edge
                self.edges[2].visual.SetOffsetX2(0.0)?;
                self.edges[2].visual.SetOffsetY2(cap_f)?;
                self.edges[2].scale.SetScaleX2(if span_h > 0.0 { 1.0 } else { 0.0 })?;
                self.edges[2].scale.SetScaleY2(span_h)?;

                // Right edge
                self.edges[3].visual.SetOffsetX2((w - 1.0).max(0.0))?;
                self.edges[3].visual.SetOffsetY2(cap_f)?;
                self.edges[3].scale.SetScaleX2(if span_h > 0.0 { 1.0 } else { 0.0 })?;
                self.edges[3].scale.SetScaleY2(span_h)?;
            } else {
                // Non-rounded single highlight strip along active edge
                for e in &self.edges {
                    e.scale.SetScaleX2(0.0)?;
                    e.scale.SetScaleY2(0.0)?;
                }
                if hl_milli > 0 {
                    match edge_id {
                        1 => {
                            self.edges[0].visual.SetOffsetX2(0.0)?;
                            self.edges[0].visual.SetOffsetY2(0.0)?;
                            self.edges[0].scale.SetScaleX2(w)?;
                            self.edges[0].scale.SetScaleY2(1.0)?;
                        }
                        2 => {
                            self.edges[1].visual.SetOffsetX2(0.0)?;
                            self.edges[1].visual.SetOffsetY2((h - 1.0).max(0.0))?;
                            self.edges[1].scale.SetScaleX2(w)?;
                            self.edges[1].scale.SetScaleY2(1.0)?;
                        }
                        3 => {
                            self.edges[2].visual.SetOffsetX2(0.0)?;
                            self.edges[2].visual.SetOffsetY2(0.0)?;
                            self.edges[2].scale.SetScaleX2(1.0)?;
                            self.edges[2].scale.SetScaleY2(h)?;
                        }
                        4 => {
                            self.edges[3].visual.SetOffsetX2((w - 1.0).max(0.0))?;
                            self.edges[3].visual.SetOffsetY2(0.0)?;
                            self.edges[3].scale.SetScaleX2(1.0)?;
                            self.edges[3].scale.SetScaleY2(h)?;
                        }
                        _ => {}
                    }
                }
            }
        }

        self.last_layout = Some(lkey);
        Ok(())
    }
}

fn is_backdrop_directly_behind(target_hwnd: HWND, backdrop_hwnd: HWND) -> bool {
    if target_hwnd.0.is_null() || backdrop_hwnd.0.is_null() {
        return false;
    }
    // SAFETY: Checking immediate next Z-order sibling of `target_hwnd` via Win32 `GetWindow`.
    unsafe { GetWindow(target_hwnd, GW_HWNDNEXT).ok() == Some(backdrop_hwnd) }
}

pub struct GlassSurface {
    hwnd: HWND,
    backdrop_hwnd: HWND,
    frame_inset_x: i32,
    frame_inset_y: i32,
    last_frame_origin: (i32, i32),
    target: IDCompositionTarget,
    root_visual: IDCompositionVisual2,
    root_clip: IDCompositionRectangleClip,
    _backdrop_container: IDCompositionVisual2,
    provider: Box<dyn BackdropProvider>,

    tint_visual: IDCompositionVisual3,
    tint_surface: IDCompositionSurface,
    tint_scale: IDCompositionScaleTransform,
    last_tint_rgb: (u8, u8, u8),
    last_tint_opacity: f32,

    noise_visual: IDCompositionVisual3,
    noise_tiles: Vec<IDCompositionVisual2>,
    noise_grid: (u32, u32),
    noise_pattern: Option<NoisePattern>,
    noise_intensity: f32,

    _rim_visual: IDCompositionVisual3,
    rim_group: RimVisualGroup,
    highlight_edge: HighlightEdge,
    highlight_opacity: f32,
    corner_radius_dip: f32,
    effective_radius_px: f32,
    is_dark: bool,
    in_live_resize: bool,
    transparency_mode: TargetTransparencyMode,
    custom_frame_rect: Option<RECT>,
    cross_band_topmost: bool,
    last_dpi: u32,

    client_size: (u32, u32),
}

impl Drop for GlassSurface {
    fn drop(&mut self) {
        self.provider.detach();
        // SAFETY: Detaching root visual from DComp target, restoring target DWM state, and destroying companion host HWND.
        unsafe {
            let _ = self.root_visual.RemoveAllVisuals();
            let _ = self.target.SetRoot(None);
            if !self.backdrop_hwnd.0.is_null() {
                let _ = DestroyWindow(self.backdrop_hwnd);
                self.backdrop_hwnd = HWND::default();
            }
        }
        if !self.hwnd.0.is_null() {
            match self.transparency_mode {
                TargetTransparencyMode::BlurBehindAlpha | TargetTransparencyMode::FlyoutAlpha => {
                    disable_target_per_pixel_alpha(self.hwnd);
                }
                TargetTransparencyMode::TaskbarTransparentGradient => {
                    restore_taskbar_native_accent(self.hwnd);
                }
                TargetTransparencyMode::ExternalComposited => {}
            }
            self.hwnd = HWND::default();
        }
    }
}

impl GlassSurface {
    pub fn attach(
        ctx: &GlassGraphicsContext,
        hwnd: HWND,
        capability: &DwmBackendCapability,
        initial_style: &SurfaceStyle,
    ) -> Result<Self, GlassError> {
        Self::attach_with_mode(
            ctx,
            hwnd,
            capability,
            initial_style,
            TargetTransparencyMode::BlurBehindAlpha,
        )
    }

    pub fn attach_taskbar(
        ctx: &GlassGraphicsContext,
        hwnd: HWND,
        capability: &DwmBackendCapability,
        initial_style: &SurfaceStyle,
    ) -> Result<Self, GlassError> {
        Self::attach_with_mode(
            ctx,
            hwnd,
            capability,
            initial_style,
            TargetTransparencyMode::TaskbarTransparentGradient,
        )
    }

    pub fn attach_flyout(
        ctx: &GlassGraphicsContext,
        hwnd: HWND,
        capability: &DwmBackendCapability,
        initial_style: &SurfaceStyle,
    ) -> Result<Self, GlassError> {
        Self::attach_with_mode(
            ctx,
            hwnd,
            capability,
            initial_style,
            TargetTransparencyMode::FlyoutAlpha,
        )
    }

    pub fn attach_external_rect(
        ctx: &GlassGraphicsContext,
        hwnd: HWND,
        custom_rect: Option<RECT>,
        capability: &DwmBackendCapability,
        initial_style: &SurfaceStyle,
    ) -> Result<Self, GlassError> {
        Self::attach_internal(
            ctx,
            hwnd,
            capability,
            initial_style,
            TargetTransparencyMode::ExternalComposited,
            custom_rect,
        )
    }

    pub fn set_custom_frame_rect(&mut self, rect: Option<RECT>) {
        self.custom_frame_rect = rect;
    }

    pub fn attach_with_mode(
        ctx: &GlassGraphicsContext,
        hwnd: HWND,
        capability: &DwmBackendCapability,
        initial_style: &SurfaceStyle,
        transparency_mode: TargetTransparencyMode,
    ) -> Result<Self, GlassError> {
        Self::attach_internal(ctx, hwnd, capability, initial_style, transparency_mode, None)
    }

    fn attach_internal(
        ctx: &GlassGraphicsContext,
        hwnd: HWND,
        capability: &DwmBackendCapability,
        initial_style: &SurfaceStyle,
        transparency_mode: TargetTransparencyMode,
        custom_frame_rect: Option<RECT>,
    ) -> Result<Self, GlassError> {
        // SAFETY: Validating target HWND and checking visibility before creating companion backdrop host.
        if hwnd.0.is_null() || !unsafe { IsWindow(hwnd).as_bool() } {
            return Err(GlassError::InvalidWindow);
        }
        if !is_target_render_visible(hwnd, transparency_mode) {
            return Err(GlassError::InvalidWindow);
        }
        let is_taskbar = matches!(
            transparency_mode,
            TargetTransparencyMode::TaskbarTransparentGradient
                | TargetTransparencyMode::FlyoutAlpha
                | TargetTransparencyMode::ExternalComposited
        );
        let (frame_rc, inset_x, inset_y) = match custom_frame_rect {
            Some(rc) if rc.right > rc.left && rc.bottom > rc.top => (rc, 0, 0),
            _ => query_visible_frame_and_insets(hwnd, is_taskbar),
        };
        let fw = (frame_rc.right - frame_rc.left).max(1) as u32;
        let fh = (frame_rc.bottom - frame_rc.top).max(1) as u32;

        // Zero-flash: create backdrop host HIDDEN until the first `#164` frame is committed & ready.
        let (backdrop_hwnd, cross_band_topmost) =
            create_backdrop_host_window(frame_rc, hwnd, false)?;
        let dev = ctx.desktop_device();
        // SAFETY: Creating a non-topmost DComp target on companion `backdrop_hwnd` (matching probe.rs:274).
        let target_res = unsafe {
            let target = dev.CreateTargetForHwnd(backdrop_hwnd, false)?;
            let root: IDCompositionVisual2 = dev.CreateVisual()?;
            let root_clip: IDCompositionRectangleClip = dev.CreateRectangleClip()?;
            root.SetClip(&root_clip)?;
            let backdrop_container: IDCompositionVisual2 = dev.CreateVisual()?;

            let tint_v2: IDCompositionVisual2 = dev.CreateVisual()?;
            let tint_visual: IDCompositionVisual3 = tint_v2.cast()?;
            let tint_surface = dev.CreateSurface(
                1,
                1,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                DXGI_ALPHA_MODE_PREMULTIPLIED,
            )?;
            let tint_scale = dev.CreateScaleTransform()?;
            tint_visual.SetContent(&tint_surface)?;
            tint_visual.SetTransform(&tint_scale)?;

            let noise_v2: IDCompositionVisual2 = dev.CreateVisual()?;
            let noise_visual: IDCompositionVisual3 = noise_v2.cast()?;

            let rim_v2: IDCompositionVisual2 = dev.CreateVisual()?;
            let rim_visual: IDCompositionVisual3 = rim_v2.cast()?;

            root.AddVisual(&backdrop_container, false, None)?;
            root.AddVisual(&tint_visual, true, &backdrop_container)?;
            root.AddVisual(&noise_visual, true, &tint_visual)?;
            root.AddVisual(&rim_visual, true, &noise_visual)?;
            target.SetRoot(&root)?;

            Ok::<_, windows::core::Error>((
                target,
                root,
                root_clip,
                backdrop_container,
                tint_visual,
                tint_surface,
                tint_scale,
                noise_visual,
                rim_visual,
            ))
        };

        let (
            target,
            root_visual,
            root_clip,
            backdrop_container,
            tint_visual,
            tint_surface,
            tint_scale,
            noise_visual,
            rim_visual,
        ) = match target_res {
            Ok(v) => v,
            Err(err) => {
                // SAFETY: Cleaning up `backdrop_hwnd` if DComp visual setup fails.
                unsafe {
                    let _ = DestroyWindow(backdrop_hwnd);
                }
                return Err(err.into());
            }
        };

        let rim_group = match RimVisualGroup::new(ctx, &rim_visual) {
            Ok(rg) => rg,
            Err(err) => {
                // SAFETY: Cleaning up `backdrop_hwnd` if rim group setup fails.
                unsafe {
                    let _ = DestroyWindow(backdrop_hwnd);
                }
                return Err(err);
            }
        };

        let mut provider = create_backdrop_provider(capability);
        if let Err(err) = provider.attach(ctx, &backdrop_container, backdrop_hwnd, hwnd) {
            // SAFETY: Cleaning up `backdrop_hwnd` if backdrop provider attach fails.
            unsafe {
                let _ = DestroyWindow(backdrop_hwnd);
            }
            return Err(err);
        }

        let mut surface = Self {
            hwnd,
            backdrop_hwnd,
            frame_inset_x: inset_x,
            frame_inset_y: inset_y,
            last_frame_origin: (frame_rc.left, frame_rc.top),
            target,
            root_visual,
            root_clip,
            _backdrop_container: backdrop_container,
            provider,
            tint_visual,
            tint_surface,
            tint_scale,
            last_tint_rgb: (255, 255, 255),
            last_tint_opacity: -1.0,
            noise_visual,
            noise_tiles: Vec::new(),
            noise_grid: (0, 0),
            noise_pattern: None,
            noise_intensity: -1.0,
            _rim_visual: rim_visual,
            rim_group,
            highlight_edge: initial_style.highlight_edge,
            highlight_opacity: initial_style.highlight_opacity,
            corner_radius_dip: initial_style.corner_radius,
            effective_radius_px: 0.0,
            is_dark: initial_style.is_dark,
            in_live_resize: false,
            transparency_mode,
            custom_frame_rect,
            cross_band_topmost,
            last_dpi: 0,
            client_size: (fw, fh),
        };

        match transparency_mode {
            TargetTransparencyMode::BlurBehindAlpha | TargetTransparencyMode::FlyoutAlpha => {
                enable_target_per_pixel_alpha(hwnd);
            }
            TargetTransparencyMode::TaskbarTransparentGradient => {
                enable_taskbar_transparent_accent(hwnd);
            }
            TargetTransparencyMode::ExternalComposited => {}
        }
        surface.apply_style_no_commit(ctx, initial_style, None)?;
        surface.sync_window_geometry_no_commit_opt(ctx, hwnd, true, true, false)?;
        ctx.commit()?;
        let insert_after = if surface.cross_band_topmost {
            HWND_TOPMOST
        } else {
            hwnd
        };
        // SAFETY: Wait for the initial `#164` + tint + noise frame to finish compositing before revealing `backdrop_hwnd`.
        unsafe {
            let _ = ctx.desktop_device().WaitForCommitCompletion();
            let _ = SetWindowPos(
                backdrop_hwnd,
                insert_after,
                surface.last_frame_origin.0,
                surface.last_frame_origin.1,
                surface.client_size.0 as i32,
                surface.client_size.1 as i32,
                SWP_NOACTIVATE | SWP_NOCOPYBITS | SWP_NOSENDCHANGING | SWP_SHOWWINDOW,
            );
        }

        Ok(surface)
    }

    pub fn refresh_target_transparency(&self) {
        enable_target_per_pixel_alpha(self.hwnd);
    }

    pub fn active_backend(&self) -> &'static str {
        self.provider.kind()
    }

    pub fn has_wallpaper_image(&self) -> bool {
        self.provider.has_wallpaper_image()
    }

    pub fn has_desktop_icons_layer(&self) -> bool {
        self.provider.has_desktop_icons_layer()
    }

    pub fn refresh_wallpaper(&mut self, ctx: &GlassGraphicsContext) -> Result<(), GlassError> {
        ctx.invalidate_wallpaper();
        self.provider.refresh_wallpaper(ctx)?;
        ctx.commit()
    }

    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }

    pub fn backdrop_hwnd(&self) -> HWND {
        self.backdrop_hwnd
    }

    pub fn mark_target_destroyed(&mut self) {
        self.hwnd = HWND::default();
    }

    pub fn frame_insets(&self) -> (i32, i32) {
        (self.frame_inset_x, self.frame_inset_y)
    }

    pub fn is_corner_rgn_active(&self) -> bool {
        self.effective_radius_px > 0.5
    }

    pub fn effective_corner_radius_px(&self) -> f32 {
        self.effective_radius_px
    }

    pub fn set_live_resize(
        &mut self,
        ctx: &GlassGraphicsContext,
        active: bool,
    ) -> Result<(), GlassError> {
        if self.in_live_resize == active {
            return Ok(());
        }
        self.in_live_resize = active;
        // 9-slice rim repositions with zero surface reallocations, so keep it visible during live resize.
        if !active {
            self.ensure_rim_surface_and_paint(ctx)?;
            return ctx.commit();
        }
        Ok(())
    }

    pub fn sync_bounds_fast(
        &mut self,
        ctx: &GlassGraphicsContext,
        win_origin: (i32, i32),
        win_size: (i32, i32),
    ) -> Result<(), GlassError> {
        let caller_is_pm_v2 = is_thread_per_monitor_v2();
        let _dpi = DpiContextGuard::enter_pm_v2();
        let (fx, fy, cw, ch) = match self.custom_frame_rect {
            Some(rc) if rc.right > rc.left && rc.bottom > rc.top => {
                self.frame_inset_x = 0;
                self.frame_inset_y = 0;
                (
                    rc.left,
                    rc.top,
                    (rc.right - rc.left).max(1) as u32,
                    (rc.bottom - rc.top).max(1) as u32,
                )
            }
            _ if caller_is_pm_v2 => {
                let fx = win_origin.0 + self.frame_inset_x;
                let fy = win_origin.1 + self.frame_inset_y;
                let cw = (win_size.0 - self.frame_inset_x * 2).max(1) as u32;
                let ch = (win_size.1 - self.frame_inset_x - self.frame_inset_y).max(1) as u32;
                (fx, fy, cw, ch)
            }
            _ => {
                let is_taskbar = matches!(
                    self.transparency_mode,
                    TargetTransparencyMode::TaskbarTransparentGradient
                        | TargetTransparencyMode::FlyoutAlpha
                        | TargetTransparencyMode::ExternalComposited
                );
                let (frame_rc, inset_x, inset_y) =
                    query_visible_frame_and_insets(self.hwnd, is_taskbar);
                self.frame_inset_x = inset_x;
                self.frame_inset_y = inset_y;
                (
                    frame_rc.left,
                    frame_rc.top,
                    (frame_rc.right - frame_rc.left).max(1) as u32,
                    (frame_rc.bottom - frame_rc.top).max(1) as u32,
                )
            }
        };
        self.last_frame_origin = (fx, fy);
        self.client_size = (cw, ch);

        let needs_z = if self.cross_band_topmost {
            // SAFETY: Checking topmost flag for cross-band backdrop window.
            unsafe {
                (GetWindowLongPtrW(self.backdrop_hwnd, GWL_EXSTYLE) & (WS_EX_TOPMOST.0 as isize))
                    == 0
            }
        } else {
            !is_backdrop_directly_behind(self.hwnd, self.backdrop_hwnd)
        };
        let insert_after = if self.cross_band_topmost {
            HWND_TOPMOST
        } else {
            self.hwnd
        };
        // SAFETY: Moving and resizing companion `backdrop_hwnd` in lockstep with `self.hwnd`.
        unsafe {
            if needs_z {
                let _ = SetWindowPos(
                    self.backdrop_hwnd,
                    insert_after,
                    fx,
                    fy,
                    cw as i32,
                    ch as i32,
                    SWP_NOACTIVATE | SWP_NOCOPYBITS | SWP_NOSENDCHANGING | SWP_SHOWWINDOW,
                );
            } else {
                let _ = SetWindowPos(
                    self.backdrop_hwnd,
                    HWND::default(),
                    fx,
                    fy,
                    cw as i32,
                    ch as i32,
                    SWP_NOACTIVATE
                        | SWP_NOZORDER
                        | SWP_NOCOPYBITS
                        | SWP_NOSENDCHANGING
                        | SWP_SHOWWINDOW,
                );
            }
            self.tint_scale.SetScaleX2(cw as f32)?;
            self.tint_scale.SetScaleY2(ch as f32)?;
            let clip = D2D_RECT_F {
                left: 0.0,
                top: 0.0,
                right: cw as f32,
                bottom: ch as f32,
            };
            self.noise_visual.SetClip2(&clip)?;
        }
        if let Some(pattern) = self.noise_pattern {
            if compute_noise_grid_dims(cw, ch, SHARED_NOISE_TILE_DIM) != self.noise_grid {
                self.ensure_noise_surface(ctx, pattern)?;
            }
        }
        self.update_root_clip()?;
        self.ensure_rim_surface_and_paint(ctx)?;
        self.provider
            .sync_geometry(ctx, self.backdrop_hwnd, (fx, fy), (cw, ch), false, false)?;
        ctx.commit()
    }

    pub fn sync_position_fast(
        &mut self,
        ctx: &GlassGraphicsContext,
        window_origin: (i32, i32),
    ) -> Result<(), GlassError> {
        let caller_is_pm_v2 = is_thread_per_monitor_v2();
        let _dpi = DpiContextGuard::enter_pm_v2();
        let (fx, fy) = match self.custom_frame_rect {
            Some(rc) if rc.right > rc.left && rc.bottom > rc.top => (rc.left, rc.top),
            _ if caller_is_pm_v2 => (
                window_origin.0 + self.frame_inset_x,
                window_origin.1 + self.frame_inset_y,
            ),
            _ => {
                let is_taskbar = matches!(
                    self.transparency_mode,
                    TargetTransparencyMode::TaskbarTransparentGradient
                        | TargetTransparencyMode::FlyoutAlpha
                        | TargetTransparencyMode::ExternalComposited
                );
                let (frame_rc, inset_x, inset_y) =
                    query_visible_frame_and_insets(self.hwnd, is_taskbar);
                self.frame_inset_x = inset_x;
                self.frame_inset_y = inset_y;
                (frame_rc.left, frame_rc.top)
            }
        };
        self.last_frame_origin = (fx, fy);
        let needs_z = if self.cross_band_topmost {
            // SAFETY: Checking topmost flag for cross-band backdrop window.
            unsafe {
                (GetWindowLongPtrW(self.backdrop_hwnd, GWL_EXSTYLE) & (WS_EX_TOPMOST.0 as isize))
                    == 0
            }
        } else {
            !is_backdrop_directly_behind(self.hwnd, self.backdrop_hwnd)
        };
        let insert_after = if self.cross_band_topmost {
            HWND_TOPMOST
        } else {
            self.hwnd
        };
        // SAFETY: Moving companion `backdrop_hwnd` and restoring its Z-order immediately behind `self.hwnd` if needed.
        unsafe {
            if needs_z {
                let _ = SetWindowPos(
                    self.backdrop_hwnd,
                    insert_after,
                    fx,
                    fy,
                    0,
                    0,
                    SWP_NOACTIVATE | SWP_NOSIZE | SWP_NOCOPYBITS | SWP_NOSENDCHANGING,
                );
            } else {
                let _ = SetWindowPos(
                    self.backdrop_hwnd,
                    HWND::default(),
                    fx,
                    fy,
                    0,
                    0,
                    SWP_NOACTIVATE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOCOPYBITS | SWP_NOSENDCHANGING,
                );
            }
        }
        self.provider
            .sync_geometry(ctx, self.backdrop_hwnd, (fx, fy), self.client_size, false, false)?;
        ctx.commit()
    }

    pub fn ensure_z_order(&mut self, ctx: &GlassGraphicsContext) -> Result<(), GlassError> {
        if self.hwnd.0.is_null() || self.backdrop_hwnd.0.is_null() {
            return Ok(());
        }
        if !is_target_render_visible(self.hwnd, self.transparency_mode) {
            // SAFETY: Hiding companion backdrop when target window is hidden, minimized, or cloaked.
            unsafe {
                let _ = ShowWindow(self.backdrop_hwnd, SW_HIDE);
            }
            return Ok(());
        }

        let is_taskbar = matches!(
            self.transparency_mode,
            TargetTransparencyMode::TaskbarTransparentGradient
                | TargetTransparencyMode::FlyoutAlpha
                | TargetTransparencyMode::ExternalComposited
        );
        let (frame_rc, _, _) = match self.custom_frame_rect {
            Some(rc) if rc.right > rc.left && rc.bottom > rc.top => (rc, 0, 0),
            _ => query_visible_frame_and_insets(self.hwnd, is_taskbar),
        };
        let fw = (frame_rc.right - frame_rc.left).max(1) as u32;
        let fh = (frame_rc.bottom - frame_rc.top).max(1) as u32;
        // SAFETY: Querying per-window DPI for `self.hwnd` to detect cross-monitor DPI changes.
        let cur_dpi = unsafe {
            let d = GetDpiForWindow(self.hwnd);
            if d == 0 { 96 } else { d }
        };
        if (frame_rc.left, frame_rc.top) != self.last_frame_origin
            || (fw, fh) != self.client_size
            || cur_dpi != self.last_dpi
        {
            self.sync_window_geometry_no_commit(ctx, self.hwnd, true, cur_dpi != self.last_dpi)?;
            return ctx.commit();
        }
        let _dpi = DpiContextGuard::enter_pm_v2();

        // SAFETY: Querying topmost style and visibility of `self.hwnd` and `self.backdrop_hwnd`.
        let (target_topmost, backdrop_topmost, backdrop_vis) = unsafe {
            let t_top =
                (GetWindowLongPtrW(self.hwnd, GWL_EXSTYLE) & (WS_EX_TOPMOST.0 as isize)) != 0;
            let b_top = (GetWindowLongPtrW(self.backdrop_hwnd, GWL_EXSTYLE)
                & (WS_EX_TOPMOST.0 as isize))
                != 0;
            let b_vis = IsWindowVisible(self.backdrop_hwnd).as_bool();
            (t_top, b_top, b_vis)
        };
        let needs_z = if self.cross_band_topmost {
            !backdrop_topmost || !backdrop_vis
        } else {
            (target_topmost != backdrop_topmost)
                || !is_backdrop_directly_behind(self.hwnd, self.backdrop_hwnd)
                || !backdrop_vis
        };
        if needs_z {
            let insert_after = if self.cross_band_topmost {
                HWND_TOPMOST
            } else {
                self.hwnd
            };
            // SAFETY: Pulling companion `backdrop_hwnd` into the matching topmost band and directly behind `self.hwnd`.
            unsafe {
                if (target_topmost || self.cross_band_topmost) && !backdrop_topmost {
                    let _ = SetWindowPos(
                        self.backdrop_hwnd,
                        HWND_TOPMOST,
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOSENDCHANGING,
                    );
                }
                let _ = SetWindowPos(
                    self.backdrop_hwnd,
                    insert_after,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE
                        | SWP_NOSIZE
                        | SWP_NOACTIVATE
                        | SWP_NOCOPYBITS
                        | SWP_NOSENDCHANGING
                        | SWP_SHOWWINDOW,
                );
            }
        }
        let dirty = self.provider.sync_geometry(
            ctx,
            self.backdrop_hwnd,
            self.last_frame_origin,
            self.client_size,
            true,
            false,
        )?;
        if needs_z || dirty {
            ctx.commit()?;
        }
        Ok(())
    }

    pub fn sync_window_geometry(
        &mut self,
        ctx: &GlassGraphicsContext,
        hwnd: HWND,
    ) -> Result<(), GlassError> {
        self.sync_window_geometry_opts(ctx, hwnd, true, false)
    }

    pub fn sync_window_geometry_opts(
        &mut self,
        ctx: &GlassGraphicsContext,
        hwnd: HWND,
        refresh_z_order: bool,
        refresh_monitors: bool,
    ) -> Result<(), GlassError> {
        self.sync_window_geometry_no_commit(ctx, hwnd, refresh_z_order, refresh_monitors)?;
        ctx.commit()
    }

    pub fn apply_style(
        &mut self,
        ctx: &GlassGraphicsContext,
        style: &SurfaceStyle,
        animate_ms: Option<u32>,
    ) -> Result<(), GlassError> {
        self.apply_style_no_commit(ctx, style, animate_ms)?;
        ctx.commit()
    }

    pub fn detach(&mut self, ctx: &GlassGraphicsContext) {
        self.provider.detach();
        // SAFETY: Clearing DComp visual tree, destroying companion host HWND, and committing.
        unsafe {
            let _ = self.root_visual.RemoveAllVisuals();
            let _ = self.target.SetRoot(None);
            if !self.backdrop_hwnd.0.is_null() {
                let _ = DestroyWindow(self.backdrop_hwnd);
                self.backdrop_hwnd = HWND::default();
            }
        }
        if !self.hwnd.0.is_null() {
            match self.transparency_mode {
                TargetTransparencyMode::BlurBehindAlpha | TargetTransparencyMode::FlyoutAlpha => {
                    disable_target_per_pixel_alpha(self.hwnd);
                }
                TargetTransparencyMode::TaskbarTransparentGradient => {
                    restore_taskbar_native_accent(self.hwnd);
                }
                TargetTransparencyMode::ExternalComposited => {}
            }
            self.hwnd = HWND::default();
        }
        let _ = ctx.commit();
    }

    pub fn detach_on_destroy(&mut self, ctx: &GlassGraphicsContext) {
        self.provider.detach();
        // SAFETY: Tearing down DComp visuals and companion backdrop HWND without touching
        // the already-destroying target `self.hwnd` (prevents UxTheme/DWM teardown AVs).
        unsafe {
            let _ = self.root_visual.RemoveAllVisuals();
            let _ = self.target.SetRoot(None);
            if !self.backdrop_hwnd.0.is_null() {
                let _ = DestroyWindow(self.backdrop_hwnd);
                self.backdrop_hwnd = HWND::default();
            }
        }
        self.hwnd = HWND::default();
        let _ = ctx.commit();
    }

    pub fn hide_backdrop(&self) {
        if !self.backdrop_hwnd.0.is_null() {
            // SAFETY: Hiding companion backdrop host window when target flyout/window closes.
            unsafe {
                let _ = ShowWindow(self.backdrop_hwnd, SW_HIDE);
            }
        }
    }

    fn sync_window_geometry_no_commit(
        &mut self,
        ctx: &GlassGraphicsContext,
        hwnd: HWND,
        refresh_z_order: bool,
        refresh_monitors: bool,
    ) -> Result<(), GlassError> {
        self.sync_window_geometry_no_commit_opt(ctx, hwnd, refresh_z_order, refresh_monitors, true)
    }

    fn sync_window_geometry_no_commit_opt(
        &mut self,
        ctx: &GlassGraphicsContext,
        hwnd: HWND,
        refresh_z_order: bool,
        refresh_monitors: bool,
        show_backdrop: bool,
    ) -> Result<(), GlassError> {
        if !is_target_render_visible(hwnd, self.transparency_mode) {
            // SAFETY: Hiding companion backdrop when target window is hidden, minimized, or cloaked.
            unsafe {
                let _ = ShowWindow(self.backdrop_hwnd, SW_HIDE);
            }
            return Ok(());
        }

        let _dpi = DpiContextGuard::enter_pm_v2();
        let is_taskbar = matches!(
            self.transparency_mode,
            TargetTransparencyMode::TaskbarTransparentGradient
                | TargetTransparencyMode::FlyoutAlpha
                | TargetTransparencyMode::ExternalComposited
        );
        let (frame_rc, inset_x, inset_y) = match self.custom_frame_rect {
            Some(rc) if rc.right > rc.left && rc.bottom > rc.top => (rc, 0, 0),
            _ => query_visible_frame_and_insets(hwnd, is_taskbar),
        };
        self.frame_inset_x = inset_x;
        self.frame_inset_y = inset_y;
        self.last_frame_origin = (frame_rc.left, frame_rc.top);
        // SAFETY: Recording current per-window DPI for cross-monitor change detection.
        self.last_dpi = unsafe {
            let d = GetDpiForWindow(hwnd);
            if d == 0 { 96 } else { d }
        };

        let cw = (frame_rc.right - frame_rc.left).max(1) as u32;
        let ch = (frame_rc.bottom - frame_rc.top).max(1) as u32;
        self.client_size = (cw, ch);

        let mut swp_flags = SWP_NOACTIVATE | SWP_NOCOPYBITS | SWP_NOSENDCHANGING;
        if show_backdrop {
            swp_flags |= SWP_SHOWWINDOW;
        }
        let insert_after = if self.cross_band_topmost {
            HWND_TOPMOST
        } else {
            hwnd
        };
        // SAFETY: Positioning companion `backdrop_hwnd` directly beneath `hwnd` at visible DWM frame bounds.
        unsafe {
            let _ = SetWindowPos(
                self.backdrop_hwnd,
                insert_after,
                frame_rc.left,
                frame_rc.top,
                cw as i32,
                ch as i32,
                swp_flags,
            );
        }

        let _ = self.provider.sync_geometry(
            ctx,
            self.backdrop_hwnd,
            (frame_rc.left, frame_rc.top),
            (cw, ch),
            refresh_z_order,
            refresh_monitors,
        )?;

        // SAFETY: Updating tint scale and noise clip rect to match current client dimensions.
        unsafe {
            self.tint_scale.SetScaleX2(cw as f32)?;
            self.tint_scale.SetScaleY2(ch as f32)?;

            let clip = D2D_RECT_F {
                left: 0.0,
                top: 0.0,
                right: cw as f32,
                bottom: ch as f32,
            };
            self.noise_visual.SetClip2(&clip)?;
        }

        if let Some(pattern) = self.noise_pattern {
            self.ensure_noise_surface(ctx, pattern)?;
        }
        self.effective_radius_px =
            compute_target_corner_radius_px(hwnd, self.corner_radius_dip, self.transparency_mode);
        self.update_root_clip()?;
        self.ensure_rim_surface_and_paint(ctx)?;
        Ok(())
    }

    fn apply_style_no_commit(
        &mut self,
        ctx: &GlassGraphicsContext,
        style: &SurfaceStyle,
        animate_ms: Option<u32>,
    ) -> Result<(), GlassError> {
        self.provider.apply_effects(
            Some(ctx),
            style.blur_radius,
            style.saturation,
            style.color_scale,
            style.luminosity_lift,
            animate_ms,
        )?;

        let tint = style.tint.clamped();
        let rgb = (tint.r, tint.g, tint.b);
        if self.last_tint_rgb != rgb {
            let surf = self.tint_surface.clone();
            self.paint_solid_1x1(&surf, ctx, rgb.0, rgb.1, rgb.2)?;
            self.last_tint_rgb = rgb;
        }

        let prev_tint_op = self.last_tint_opacity;
        if (prev_tint_op - tint.opacity).abs() > 0.001 {
            let start = if prev_tint_op < 0.0 {
                tint.opacity
            } else {
                prev_tint_op
            };
            Self::set_or_animate_opacity(
                ctx,
                &self.tint_visual,
                start,
                tint.opacity,
                animate_ms,
            )?;
            self.last_tint_opacity = tint.opacity;
        }

        if self.noise_pattern != Some(style.noise_pattern) {
            self.noise_pattern = Some(style.noise_pattern);
            self.noise_grid = (0, 0);
            self.ensure_noise_surface(ctx, style.noise_pattern)?;
        }

        let noise_op = style.noise_intensity.clamp(0.0, 0.60);
        if (self.noise_intensity - noise_op).abs() > 0.001 {
            let start_noise = if self.noise_intensity < 0.0 {
                noise_op
            } else {
                self.noise_intensity
            };
            Self::set_or_animate_opacity(ctx, &self.noise_visual, start_noise, noise_op, animate_ms)?;
            self.noise_intensity = noise_op;
        }

        let prev_hl = self.highlight_opacity;
        let hl_target = if style.highlight_edge == HighlightEdge::None {
            0.0
        } else {
            style.highlight_opacity.clamp(0.0, 0.5)
        };
        let style_changed = self.highlight_edge != style.highlight_edge
            || (prev_hl - hl_target).abs() > 0.001
            || (self.corner_radius_dip - style.corner_radius).abs() > 0.01
            || self.is_dark != style.is_dark;

        self.highlight_edge = style.highlight_edge;
        self.highlight_opacity = hl_target;
        self.corner_radius_dip = style.corner_radius;
        self.is_dark = style.is_dark;

        if style_changed && !self.hwnd.0.is_null() {
            self.effective_radius_px = compute_target_corner_radius_px(
                self.hwnd,
                self.corner_radius_dip,
                self.transparency_mode,
            );
            self.update_root_clip()?;
            self.ensure_rim_surface_and_paint(ctx)?;
        }

        let _ = TintSpec::default();
        Ok(())
    }

    fn set_or_animate_opacity(
        ctx: &GlassGraphicsContext,
        visual: &IDCompositionVisual3,
        from: f32,
        to: f32,
        animate_ms: Option<u32>,
    ) -> Result<(), GlassError> {
        let ms = animate_ms.unwrap_or(0);
        if ms == 0 || (from - to).abs() < 0.001 {
            // SAFETY: Setting immediate scalar opacity on `IDCompositionVisual3`.
            unsafe {
                visual.SetOpacity2(to)?;
            }
            return Ok(());
        }

        let dur = (ms as f64) / 1000.0;
        let delta = to - from;
        // Ease-out cubic: f(t) = from + delta * (1 - (1 - t/dur)^3)
        // = from + (3*delta/dur)*t - (3*delta/dur^2)*t^2 + (delta/dur^3)*t^3
        let c1 = (3.0 * delta as f64 / dur) as f32;
        let c2 = (-3.0 * delta as f64 / (dur * dur)) as f32;
        let c3 = (delta as f64 / (dur * dur * dur)) as f32;

        // SAFETY: Creating a GPU-evaluated `IDCompositionAnimation` for smooth 120+ FPS opacity transitions,
        // falling back to immediate `SetOpacity2` if animation binding fails.
        unsafe {
            let anim_res: windows::core::Result<()> = (|| {
                let anim: IDCompositionAnimation = ctx.desktop_device().CreateAnimation()?;
                anim.AddCubic(0.0, from, c1, c2, c3)?;
                anim.End(dur, to)?;
                visual.SetOpacity(&anim)?;
                Ok(())
            })();
            if anim_res.is_err() {
                visual.SetOpacity2(to)?;
            }
        }
        Ok(())
    }

    fn update_root_clip(&self) -> Result<(), GlassError> {
        let (cw, ch) = self.client_size;
        let max_r = ((cw.min(ch) as f32) * 0.5).max(0.0);
        let r = self.effective_radius_px.clamp(0.0, max_r);
        // SAFETY: Updating `IDCompositionRectangleClip` bounds and corner radii on `root_visual`.
        unsafe {
            self.root_clip.SetLeft2(0.0)?;
            self.root_clip.SetTop2(0.0)?;
            self.root_clip.SetRight2(cw as f32)?;
            self.root_clip.SetBottom2(ch as f32)?;
            self.root_clip.SetTopLeftRadiusX2(r)?;
            self.root_clip.SetTopLeftRadiusY2(r)?;
            self.root_clip.SetTopRightRadiusX2(r)?;
            self.root_clip.SetTopRightRadiusY2(r)?;
            self.root_clip.SetBottomLeftRadiusX2(r)?;
            self.root_clip.SetBottomLeftRadiusY2(r)?;
            self.root_clip.SetBottomRightRadiusX2(r)?;
            self.root_clip.SetBottomRightRadiusY2(r)?;
        }
        Ok(())
    }

    fn ensure_rim_surface_and_paint(&mut self, ctx: &GlassGraphicsContext) -> Result<(), GlassError> {
        let cw = self.client_size.0.max(1);
        let ch = self.client_size.1.max(1);
        self.rim_group.update_style_and_layout(
            ctx,
            cw,
            ch,
            self.effective_radius_px,
            self.is_dark,
            self.highlight_edge,
            self.highlight_opacity,
        )
    }

    fn paint_solid_1x1(
        &self,
        surface: &IDCompositionSurface,
        ctx: &GlassGraphicsContext,
        r: u8,
        g: u8,
        b: u8,
    ) -> Result<(), GlassError> {
        let color = D2D1_COLOR_F {
            r: (r as f32) / 255.0,
            g: (g as f32) / 255.0,
            b: (b as f32) / 255.0,
            a: 1.0,
        };
        ctx.draw_surface(surface, |dc| {
            // SAFETY: Inside active D2D1 `BeginDraw`/`EndDraw` transaction.
            unsafe {
                dc.Clear(Some(&color));
            }
            Ok(())
        })
    }

    fn ensure_noise_surface(
        &mut self,
        ctx: &GlassGraphicsContext,
        pattern: NoisePattern,
    ) -> Result<(), GlassError> {
        let grid = compute_noise_grid_dims(
            self.client_size.0,
            self.client_size.1,
            SHARED_NOISE_TILE_DIM,
        );
        if self.noise_grid == grid && !self.noise_tiles.is_empty() && self.noise_pattern == Some(pattern) {
            return Ok(());
        }

        let shared_surf = ctx.noise_tile_surface(pattern)?;
        let dev = ctx.desktop_device();
        // SAFETY: Rebuilding a minimal grid of lightweight DComp child visuals referencing the single shared 512x512 noise surface.
        unsafe {
            let _ = self.noise_visual.RemoveAllVisuals();
            self.noise_tiles.clear();
            let total = (grid.0 as usize).saturating_mul(grid.1 as usize);
            self.noise_tiles.reserve(total);
            for gy in 0..grid.1 {
                let oy = (gy * SHARED_NOISE_TILE_DIM) as f32;
                for gx in 0..grid.0 {
                    let ox = (gx * SHARED_NOISE_TILE_DIM) as f32;
                    let v: IDCompositionVisual2 = dev.CreateVisual()?;
                    v.SetContent(&shared_surf)?;
                    v.SetOffsetX2(ox)?;
                    v.SetOffsetY2(oy)?;
                    self.noise_visual.AddVisual(&v, false, None)?;
                    self.noise_tiles.push(v);
                }
            }
        }
        self.noise_grid = grid;
        self.noise_pattern = Some(pattern);
        Ok(())
    }
}
