use std::sync::Once;

use explorer_glass_dwm::DwmBackendCapability;
use windows::core::{w, Interface};
use windows::Win32::Foundation::{BOOL, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_GRADIENT_STOP, D2D1_PIXEL_FORMAT,
    D2D_POINT_2F, D2D_RECT_F, D2D_SIZE_U,
};
use windows::Foundation::Numerics::Matrix3x2;
use windows::Win32::Graphics::Direct2D::{
    ID2D1Bitmap, ID2D1BitmapBrush1, ID2D1GradientStopCollection, ID2D1LinearGradientBrush,
    ID2D1SolidColorBrush, D2D1_BITMAP_BRUSH_PROPERTIES1, D2D1_BITMAP_OPTIONS_NONE,
    D2D1_BITMAP_PROPERTIES1, D2D1_BRUSH_PROPERTIES, D2D1_BUFFER_PRECISION,
    D2D1_COLOR_INTERPOLATION_MODE_PREMULTIPLIED, D2D1_COLOR_SPACE_SRGB, D2D1_EXTEND_MODE_CLAMP,
    D2D1_EXTEND_MODE_WRAP, D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
    D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES, D2D1_ROUNDED_RECT,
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
use crate::geometry::{
    effective_corner_radius_px, is_thread_per_monitor_v2, noise_surface_bucket, DpiContextGuard,
};
use crate::graphics::{GlassError, GlassGraphicsContext};
use crate::noise::generate_blue_noise_tile;

const NOISE_TILE_SIZE: u32 = 256;
static HOST_CLASS_ONCE: Once = Once::new();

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

fn compute_target_corner_radius_px(hwnd: HWND, corner_radius_dip: f32) -> f32 {
    // SAFETY: Querying maximized state and per-window DPI for `hwnd`.
    let (is_zoomed, dpi) = unsafe {
        if !IsWindow(hwnd).as_bool() {
            (false, 96u32)
        } else {
            let zoomed = IsZoomed(hwnd).as_bool();
            let d = GetDpiForWindow(hwnd);
            (zoomed, if d == 0 { 96 } else { d })
        }
    };
    effective_corner_radius_px(corner_radius_dip, dpi, is_zoomed)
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
    noise_surface: Option<IDCompositionSurface>,
    noise_bucket: (u32, u32),
    noise_pattern: Option<NoisePattern>,
    noise_intensity: f32,

    rim_visual: IDCompositionVisual3,
    rim_surface: Option<IDCompositionSurface>,
    rim_size: (u32, u32),
    last_rim_key: Option<(u32, u32, i32, bool, u8, u32)>,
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
            noise_surface: None,
            noise_bucket: (0, 0),
            noise_pattern: None,
            noise_intensity: -1.0,
            rim_visual,
            rim_surface: None,
            rim_size: (0, 0),
            last_rim_key: None,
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
        // SAFETY: Hiding `rim_visual` during active resize prevents stretching/reallocating per-pixel D2D surfaces.
        unsafe {
            self.rim_visual.SetOpacity2(if active { 0.0 } else { 1.0 })?;
        }
        if !active {
            self.ensure_rim_surface_and_paint(ctx)?;
        }
        ctx.commit()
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
        self.update_root_clip()?;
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
        self.effective_radius_px = compute_target_corner_radius_px(hwnd, self.corner_radius_dip);
        self.update_root_clip()?;
        if !self.in_live_resize {
            self.ensure_rim_surface_and_paint(ctx)?;
        }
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
            self.noise_bucket = (0, 0);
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
            self.effective_radius_px =
                compute_target_corner_radius_px(self.hwnd, self.corner_radius_dip);
            self.update_root_clip()?;
            if !self.in_live_resize {
                self.ensure_rim_surface_and_paint(ctx)?;
            }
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
        if self.rim_surface.is_none() || self.rim_size != (cw, ch) {
            // SAFETY: Creating exact-size DComp surface for crisp 1px rounded glass rim & top specular highlight.
            let surf = unsafe {
                ctx.desktop_device().CreateSurface(
                    cw,
                    ch,
                    DXGI_FORMAT_B8G8R8A8_UNORM,
                    DXGI_ALPHA_MODE_PREMULTIPLIED,
                )?
            };
            // SAFETY: Binding newly created rim surface to `rim_visual`.
            unsafe {
                self.rim_visual.SetContent(&surf)?;
            }
            self.rim_surface = Some(surf);
            self.rim_size = (cw, ch);
            self.last_rim_key = None;
        }

        let r_tenths = (self.effective_radius_px * 10.0).round() as i32;
        let edge_id = match self.highlight_edge {
            HighlightEdge::Top => 1u8,
            HighlightEdge::Bottom => 2u8,
            HighlightEdge::Left => 3u8,
            HighlightEdge::Right => 4u8,
            HighlightEdge::None => 0u8,
        };
        let hl_milli = (self.highlight_opacity * 1000.0).round() as u32;
        let key = (cw, ch, r_tenths, self.is_dark, edge_id, hl_milli);
        if self.last_rim_key == Some(key) {
            return Ok(());
        }

        let Some(surf) = &self.rim_surface else {
            return Ok(());
        };
        let w = cw as f32;
        let h = ch as f32;
        let r = (self.effective_radius_px - 0.5).max(0.0);
        let is_dark = self.is_dark;
        let hl_edge = self.highlight_edge;
        let hl_op = self.highlight_opacity;

        ctx.draw_surface(surf, |dc| {
            // SAFETY: Inside active D2D1 `BeginDraw`/`EndDraw` transaction for `rim_surface`.
            unsafe {
                dc.Clear(Some(&D2D1_COLOR_F {
                    r: 0.0,
                    g: 0.0,
                    b: 0.0,
                    a: 0.0,
                }));

                if r > 0.5 {
                    let rounded = D2D1_ROUNDED_RECT {
                        rect: D2D_RECT_F {
                            left: 0.5,
                            top: 0.5,
                            right: (w - 0.5).max(0.5),
                            bottom: (h - 0.5).max(0.5),
                        },
                        radiusX: r,
                        radiusY: r,
                    };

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
                    let base_brush: ID2D1SolidColorBrush =
                        dc.CreateSolidColorBrush(&base_color, None)?;
                    dc.DrawRoundedRectangle(&rounded, &base_brush, 1.0, None);

                    if hl_op > 0.001 {
                        match hl_edge {
                            HighlightEdge::Top => {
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
                                        D2D1_BUFFER_PRECISION(1), // D2D1_BUFFER_PRECISION_8BPC_UNORM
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
                            HighlightEdge::Bottom => {
                                let hl_brush: ID2D1SolidColorBrush = dc.CreateSolidColorBrush(
                                    &D2D1_COLOR_F {
                                        r: 1.0,
                                        g: 1.0,
                                        b: 1.0,
                                        a: hl_op,
                                    },
                                    None,
                                )?;
                                dc.DrawLine(
                                    D2D_POINT_2F { x: r, y: h - 0.5 },
                                    D2D_POINT_2F { x: (w - r).max(r), y: h - 0.5 },
                                    &hl_brush,
                                    1.0,
                                    None,
                                );
                            }
                            HighlightEdge::Left => {
                                let hl_brush: ID2D1SolidColorBrush = dc.CreateSolidColorBrush(
                                    &D2D1_COLOR_F {
                                        r: 1.0,
                                        g: 1.0,
                                        b: 1.0,
                                        a: hl_op,
                                    },
                                    None,
                                )?;
                                dc.DrawLine(
                                    D2D_POINT_2F { x: 0.5, y: r },
                                    D2D_POINT_2F { x: 0.5, y: (h - r).max(r) },
                                    &hl_brush,
                                    1.0,
                                    None,
                                );
                            }
                            HighlightEdge::Right => {
                                let hl_brush: ID2D1SolidColorBrush = dc.CreateSolidColorBrush(
                                    &D2D1_COLOR_F {
                                        r: 1.0,
                                        g: 1.0,
                                        b: 1.0,
                                        a: hl_op,
                                    },
                                    None,
                                )?;
                                dc.DrawLine(
                                    D2D_POINT_2F { x: w - 0.5, y: r },
                                    D2D_POINT_2F { x: w - 0.5, y: (h - r).max(r) },
                                    &hl_brush,
                                    1.0,
                                    None,
                                );
                            }
                            HighlightEdge::None => {}
                        }
                    }
                } else if hl_op > 0.001 && hl_edge != HighlightEdge::None {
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
                    let hl_brush: ID2D1SolidColorBrush =
                        dc.CreateSolidColorBrush(&hl_color, None)?;
                    let (p0, p1) = match hl_edge {
                        HighlightEdge::Top => (
                            D2D_POINT_2F { x: 0.0, y: 0.5 },
                            D2D_POINT_2F { x: w, y: 0.5 },
                        ),
                        HighlightEdge::Bottom => (
                            D2D_POINT_2F { x: 0.0, y: (h - 0.5).max(0.5) },
                            D2D_POINT_2F { x: w, y: (h - 0.5).max(0.5) },
                        ),
                        HighlightEdge::Left => (
                            D2D_POINT_2F { x: 0.5, y: 0.0 },
                            D2D_POINT_2F { x: 0.5, y: h },
                        ),
                        HighlightEdge::Right => (
                            D2D_POINT_2F { x: (w - 0.5).max(0.5), y: 0.0 },
                            D2D_POINT_2F { x: (w - 0.5).max(0.5), y: h },
                        ),
                        HighlightEdge::None => (
                            D2D_POINT_2F { x: 0.0, y: 0.0 },
                            D2D_POINT_2F { x: 0.0, y: 0.0 },
                        ),
                    };
                    dc.DrawLine(p0, p1, &hl_brush, 1.0, None);
                }
            }
            Ok(())
        })?;

        self.last_rim_key = Some(key);
        Ok(())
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
        let needed = noise_surface_bucket(self.client_size.0, self.client_size.1);
        if self.noise_surface.is_some()
            && needed.0 <= self.noise_bucket.0
            && needed.1 <= self.noise_bucket.1
        {
            return Ok(());
        }

        let (bw, bh) = (
            needed.0.max(self.noise_bucket.0),
            needed.1.max(self.noise_bucket.1),
        );
        // SAFETY: Creating a 256px-bucketed DComp surface for 1:1 physical-pixel Blue Noise tiling.
        let surf = unsafe {
            ctx.desktop_device().CreateSurface(
                bw,
                bh,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                DXGI_ALPHA_MODE_PREMULTIPLIED,
            )?
        };

        let tile = generate_blue_noise_tile(pattern, NOISE_TILE_SIZE);
        ctx.draw_surface(&surf, |dc| {
            let bmp_props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.0,
                dpiY: 96.0,
                bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
                ..Default::default()
            };
            // SAFETY: Uploading deterministic 256x256 premultiplied BGRA tile and tiling via `D2D1_EXTEND_MODE_WRAP`.
            unsafe {
                let bmp1 = dc.CreateBitmap(
                    D2D_SIZE_U {
                        width: tile.width,
                        height: tile.height,
                    },
                    Some(tile.bgra_premul.as_ptr() as *const _),
                    tile.width * 4,
                    &bmp_props,
                )?;
                let bmp: ID2D1Bitmap = bmp1.into();
                let brush_props = D2D1_BITMAP_BRUSH_PROPERTIES1 {
                    extendModeX: D2D1_EXTEND_MODE_WRAP,
                    extendModeY: D2D1_EXTEND_MODE_WRAP,
                    interpolationMode: D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
                };
                let brush: ID2D1BitmapBrush1 = dc.CreateBitmapBrush(
                    &bmp,
                    Some(&brush_props),
                    Some(&D2D1_BRUSH_PROPERTIES {
                        opacity: 1.0,
                        transform: Matrix3x2::identity(),
                    }),
                )?;
                dc.Clear(Some(&D2D1_COLOR_F {
                    r: 0.0,
                    g: 0.0,
                    b: 0.0,
                    a: 0.0,
                }));
                let fill_rect = D2D_RECT_F {
                    left: 0.0,
                    top: 0.0,
                    right: bw as f32,
                    bottom: bh as f32,
                };
                dc.FillRectangle(&fill_rect, &brush);
            }
            Ok(())
        })?;

        // SAFETY: Attaching the newly filled tiled noise surface to `noise_visual`.
        unsafe {
            self.noise_visual.SetContent(&surf)?;
        }
        self.noise_surface = Some(surf);
        self.noise_bucket = (bw, bh);
        Ok(())
    }
}
