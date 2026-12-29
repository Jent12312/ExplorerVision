use std::ffi::c_void;

use explorer_glass_dwm::{format_hr, DwmBackendCapability, DwmSharedVisualApi};
use windows::core::w;
use windows::Win32::Foundation::{BOOL, HWND, RECT, SIZE};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_BORDER_MODE_HARD, D2D1_COLORMATRIX_ALPHA_MODE_STRAIGHT, D2D_MATRIX_5X4_F,
    D2D_MATRIX_5X4_F_0, D2D_MATRIX_5X4_F_0_0, D2D_RECT_F,
};
use windows::Win32::Graphics::DirectComposition::{
    IDCompositionAnimation, IDCompositionColorMatrixEffect, IDCompositionGaussianBlurEffect,
    IDCompositionSaturationEffect, IDCompositionScaleTransform, IDCompositionVisual2,
};
use windows::Win32::Graphics::Dwm::{
    DwmFlush, DwmQueryThumbnailSourceSize, DwmSetWindowAttribute, DwmUpdateThumbnailProperties,
    DWMWA_EXCLUDED_FROM_PEEK, DWM_THUMBNAIL_PROPERTIES, DWM_TNP_OPACITY, DWM_TNP_RECTDESTINATION,
    DWM_TNP_SOURCECLIENTAREAONLY, DWM_TNP_VISIBLE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, FindWindowW, GetSystemMetrics, GetWindowRect, IsWindow, IsWindowVisible,
    SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
};

use crate::geometry::{
    build_exclude_list, clamp_roi_clip, collect_above_visible_hwnds, compute_backdrop_offset,
    compute_below_window_signature_for_rect,
};
use crate::graphics::{GlassError, GlassGraphicsContext};

const DWMWA_USE_HOSTBACKDROPBRUSH: u32 = 17;

pub trait BackdropProvider {
    fn kind(&self) -> &'static str;
    fn attach(
        &mut self,
        ctx: &GlassGraphicsContext,
        container: &IDCompositionVisual2,
        backdrop_hwnd: HWND,
        target_hwnd: HWND,
    ) -> Result<(), GlassError>;
    /// Synchronizes geometry, wallpaper, desktop icons, and Z-order excludes.
    /// Returns `Ok(true)` when any DComp state changed and requires `ctx.commit()`.
    fn sync_geometry(
        &mut self,
        ctx: &GlassGraphicsContext,
        hwnd: HWND,
        client_origin: (i32, i32),
        client_size: (u32, u32),
        refresh_z_order: bool,
        refresh_monitors: bool,
    ) -> Result<bool, GlassError>;
    fn apply_effects(
        &mut self,
        ctx: Option<&GlassGraphicsContext>,
        blur_radius: f32,
        saturation: f32,
        color_scale: f32,
        luminosity_lift: f32,
        animate_ms: Option<u32>,
    ) -> Result<(), GlassError>;
    fn refresh_wallpaper(&mut self, _ctx: &GlassGraphicsContext) -> Result<(), GlassError> {
        Ok(())
    }
    fn has_wallpaper_image(&self) -> bool {
        false
    }
    fn has_desktop_icons_layer(&self) -> bool {
        false
    }
    fn detach(&mut self);
}

pub fn create_backdrop_provider(capability: &DwmBackendCapability) -> Box<dyn BackdropProvider> {
    match capability {
        DwmBackendCapability::Win10SharedVisual {
            update_flags,
            use_unit_scale,
        } => Box::new(Win10SharedVisualBackdrop::new(
            *update_flags,
            *use_unit_scale,
        )),
        DwmBackendCapability::Win11HostBackdrop => Box::new(Win11HostBackdrop::default()),
        DwmBackendCapability::FallbackFrosted { .. } => {
            Box::new(FrostedFallbackBackdrop::default())
        }
    }
}

struct EffectChain {
    blur: IDCompositionGaussianBlurEffect,
    saturation: IDCompositionSaturationEffect,
    color: IDCompositionColorMatrixEffect,
    last_sigma: f32,
}

impl EffectChain {
    fn new(ctx: &GlassGraphicsContext) -> Result<Self, GlassError> {
        // SAFETY: Building DComp effect graph: `blur (BORDER_MODE_HARD)` -> `saturation` -> `color_matrix (STRAIGHT alpha)`.
        unsafe {
            let blur = ctx.device3().CreateGaussianBlurEffect()?;
            blur.SetBorderMode(D2D1_BORDER_MODE_HARD)?;
            blur.SetStandardDeviation2(8.0)?;

            let saturation = ctx.device3().CreateSaturationEffect()?;
            saturation.SetSaturation2(1.25)?;
            saturation.SetInput(0, &blur, 0)?;

            let color = ctx.device3().CreateColorMatrixEffect()?;
            let _ = color.SetAlphaMode(D2D1_COLORMATRIX_ALPHA_MODE_STRAIGHT);
            let identity = D2D_MATRIX_5X4_F {
                Anonymous: D2D_MATRIX_5X4_F_0 {
                    Anonymous: D2D_MATRIX_5X4_F_0_0 {
                        _11: 1.0,
                        _22: 1.0,
                        _33: 1.0,
                        _44: 1.0,
                        ..Default::default()
                    },
                },
            };
            let _ = color.SetMatrix(&identity);
            color.SetInput(0, &saturation, 0)?;

            Ok(Self {
                blur,
                saturation,
                color,
                last_sigma: 8.0,
            })
        }
    }

    fn apply(
        &mut self,
        ctx: Option<&GlassGraphicsContext>,
        blur_radius: f32,
        saturation: f32,
        color_scale: f32,
        luminosity_lift: f32,
        animate_ms: Option<u32>,
    ) -> Result<(), GlassError> {
        let clamped_blur = blur_radius.clamp(0.0, 60.0);
        let sigma = clamped_blur / 3.0;
        let sat = saturation.clamp(0.0, 2.0);
        let scale = color_scale.clamp(0.1, 2.0);
        let lift = luminosity_lift.clamp(-0.2, 0.7);
        let ms = animate_ms.unwrap_or(0);
        let should_anim = ms > 0
            && ctx.is_some()
            && self.last_sigma >= 0.0
            && (self.last_sigma - sigma).abs() > 0.05;
        // SAFETY: Setting Gaussian blur (immediate or GPU-animated with safe fallback), saturation, and luminosity lift matrix on live DComp effects.
        unsafe {
            if should_anim {
                let anim_res: windows::core::Result<()> = (|| {
                    let Some(gfx) = ctx else {
                        return Err(windows::core::Error::from_win32());
                    };
                    let dur = (ms as f64) / 1000.0;
                    let from = self.last_sigma;
                    let delta = sigma - from;
                    let c1 = (3.0 * delta as f64 / dur) as f32;
                    let c2 = (-3.0 * delta as f64 / (dur * dur)) as f32;
                    let c3 = (delta as f64 / (dur * dur * dur)) as f32;
                    let anim: IDCompositionAnimation = gfx.desktop_device().CreateAnimation()?;
                    anim.AddCubic(0.0, from, c1, c2, c3)?;
                    anim.End(dur, sigma)?;
                    self.blur.SetStandardDeviation(&anim)?;
                    Ok(())
                })();
                if anim_res.is_err() {
                    self.blur.SetStandardDeviation2(sigma)?;
                }
            } else {
                self.blur.SetStandardDeviation2(sigma)?;
            }
            self.last_sigma = sigma;
            self.saturation.SetSaturation2(sat)?;
            let mat = D2D_MATRIX_5X4_F {
                Anonymous: D2D_MATRIX_5X4_F_0 {
                    Anonymous: D2D_MATRIX_5X4_F_0_0 {
                        _11: scale,
                        _22: scale,
                        _33: scale,
                        _44: 1.0,
                        _51: lift,
                        _52: lift,
                        _53: lift,
                        ..Default::default()
                    },
                },
            };
            self.color.SetMatrix(&mat)?;
        }
        Ok(())
    }
}

fn query_virtual_screen() -> (i32, i32, i32, i32) {
    let _dpi = crate::geometry::DpiContextGuard::enter_pm_v2();
    // SAFETY: Reading physical virtual desktop bounds from Win32 `GetSystemMetrics` under PMv2 DPI context.
    unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1),
            GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1),
        )
    }
}

fn vscreen_to_rect(vscreen: (i32, i32, i32, i32)) -> RECT {
    RECT {
        left: vscreen.0,
        top: vscreen.1,
        right: vscreen.0 + vscreen.2,
        bottom: vscreen.1 + vscreen.3,
    }
}

/// Computes `(src_rect, dest_size)` for ordinal `#164` (`DwmpUpdateSharedVirtualDesktopVisual`)
/// anchored at `virtual_rect` so secondary monitors with negative coordinates map 1:1.
pub fn compute_shared_visual_src_and_dest(
    virtual_rect: RECT,
    use_unit_scale: bool,
) -> (RECT, SIZE) {
    let vw = (virtual_rect.right - virtual_rect.left).max(1);
    let vh = (virtual_rect.bottom - virtual_rect.top).max(1);
    if use_unit_scale {
        (virtual_rect, SIZE { cx: 1, cy: 1 })
    } else {
        (virtual_rect, SIZE { cx: vw, cy: vh })
    }
}

/// Computes `(offset_x, offset_y, roi_clip)` aligning a `layer_rect`-origin visual to `client_origin`/`client_size`.
pub fn compute_layer_offset_and_roi(
    client_origin: (i32, i32),
    client_size: (u32, u32),
    layer_rect: RECT,
    blur_radius: f32,
) -> (f32, f32, D2D_RECT_F) {
    let client_rect = RECT {
        left: client_origin.0,
        top: client_origin.1,
        right: client_origin.0 + client_size.0 as i32,
        bottom: client_origin.1 + client_size.1 as i32,
    };
    let (ox, oy) = compute_backdrop_offset(client_rect, layer_rect.left, layer_rect.top);
    let cw = client_size.0.max(1) as f32;
    let ch = client_size.1.max(1) as f32;
    let lw = (layer_rect.right - layer_rect.left).max(1) as f32;
    let lh = (layer_rect.bottom - layer_rect.top).max(1) as f32;
    let pad = blur_radius.ceil().max(4.0);
    let rel_x = (client_origin.0 - layer_rect.left) as f32;
    let rel_y = (client_origin.1 - layer_rect.top) as f32;
    let roi = clamp_roi_clip(rel_x, rel_y, cw, ch, pad, lw, lh);
    (ox, oy, roi)
}

fn apply_layer_offset_and_roi(
    visual: &IDCompositionVisual2,
    client_origin: (i32, i32),
    client_size: (u32, u32),
    layer_rect: RECT,
    blur_radius: f32,
) -> Result<(), GlassError> {
    let (ox, oy, roi) =
        compute_layer_offset_and_roi(client_origin, client_size, layer_rect, blur_radius);
    // SAFETY: Updating DComp offset and clamped ROI clip on a live `IDCompositionVisual2`.
    unsafe {
        visual.SetOffsetX2(ox)?;
        visual.SetOffsetY2(oy)?;
        visual.SetClip2(&roi)?;
    }
    Ok(())
}

/// Finds the top-level desktop window hosting `SHELLDLL_DefView` (`Progman` or spawned `WorkerW`).
fn find_desktop_shell_hwnd() -> Option<HWND> {
    // SAFETY: Querying `Progman` and sibling `WorkerW` top-level windows for `SHELLDLL_DefView`.
    unsafe {
        let progman = FindWindowW(w!("Progman"), None).unwrap_or_default();
        if !progman.0.is_null()
            && FindWindowExW(progman, None, w!("SHELLDLL_DefView"), None)
                .ok()
                .is_some_and(|h| !h.0.is_null())
        {
            return Some(progman);
        }

        let mut cur = HWND::default();
        for _ in 0..128 {
            let Ok(next) = FindWindowExW(None, cur, w!("WorkerW"), None) else {
                break;
            };
            if next.0.is_null() {
                break;
            }
            if FindWindowExW(next, None, w!("SHELLDLL_DefView"), None)
                .ok()
                .is_some_and(|h| !h.0.is_null())
            {
                return Some(next);
            }
            cur = next;
        }

        if !progman.0.is_null() {
            Some(progman)
        } else {
            None
        }
    }
}

fn query_window_rect_or_vscreen(hwnd: HWND, fallback: RECT) -> RECT {
    let _dpi = crate::geometry::DpiContextGuard::enter_pm_v2();
    let mut rc = RECT::default();
    // SAFETY: Querying physical Win32 bounds of `hwnd` if still valid under PMv2 DPI context.
    let ok = unsafe { IsWindow(hwnd).as_bool() && GetWindowRect(hwnd, &mut rc).is_ok() };
    if ok && rc.right > rc.left && rc.bottom > rc.top {
        rc
    } else {
        fallback
    }
}

fn query_desktop_listview_rect(desk_src: HWND) -> Option<RECT> {
    let _dpi = crate::geometry::DpiContextGuard::enter_pm_v2();
    // SAFETY: Checking child `SHELLDLL_DefView` -> `SysListView32` physical bounds under PMv2.
    unsafe {
        let def_view = FindWindowExW(desk_src, None, w!("SHELLDLL_DefView"), None).ok()?;
        if def_view.0.is_null() {
            return None;
        }
        let list_view = FindWindowExW(def_view, None, w!("SysListView32"), None).ok()?;
        if list_view.0.is_null() || !IsWindow(list_view).as_bool() {
            return None;
        }
        let mut lv_rc = RECT::default();
        if GetWindowRect(list_view, &mut lv_rc).is_ok()
            && lv_rc.right > lv_rc.left
            && lv_rc.bottom > lv_rc.top
        {
            Some(lv_rc)
        } else {
            None
        }
    }
}

fn query_thumb_source_size(thumb: isize) -> Option<(i32, i32)> {
    if thumb == 0 {
        return None;
    }
    // SAFETY: Querying native DWM source surface dimensions for a live thumbnail handle.
    let sz = unsafe { DwmQueryThumbnailSourceSize(thumb).ok()? };
    if sz.cx > 0 && sz.cy > 0 {
        Some((sz.cx, sz.cy))
    } else {
        None
    }
}

/// Computes `(dest_local_rect, anchor_virtual_rect)` for a `#147` desktop/WorkerW thumbnail so DWM
/// always maps 1:1 to `DwmQueryThumbnailSourceSize` and never stretches a single-monitor source
/// across a multi-monitor virtual desktop.
pub fn compute_desktop_thumb_dest_and_rect(
    desk_win_rc: RECT,
    lv_rc: Option<RECT>,
    src_size: Option<(i32, i32)>,
    virtual_rect: RECT,
) -> (RECT, RECT) {
    let valid = |r: RECT| r.right > r.left && r.bottom > r.top;
    let base_win = if valid(desk_win_rc) {
        desk_win_rc
    } else {
        virtual_rect
    };

    if let Some((sw, sh)) = src_size.filter(|&(w, h)| w > 0 && h > 0) {
        let dest = RECT {
            left: 0,
            top: 0,
            right: sw,
            bottom: sh,
        };
        let win_w = base_win.right - base_win.left;
        let win_h = base_win.bottom - base_win.top;
        let vw = virtual_rect.right - virtual_rect.left;
        let vh = virtual_rect.bottom - virtual_rect.top;

        let anchor = if sw == win_w && sh == win_h {
            base_win
        } else if let Some(lv) = lv_rc.filter(|&r| valid(r) && (r.right - r.left) == sw && (r.bottom - r.top) == sh) {
            lv
        } else if sw == vw && sh == vh {
            virtual_rect
        } else if virtual_rect.left <= 0
            && virtual_rect.top <= 0
            && sw <= virtual_rect.right
            && sh <= virtual_rect.bottom
        {
            // Source only spans primary monitor starting at (0, 0): anchor at primary origin
            // instead of negative virtual origin so icons stay aligned without stretching.
            RECT {
                left: 0,
                top: 0,
                right: sw,
                bottom: sh,
            }
        } else {
            RECT {
                left: base_win.left,
                top: base_win.top,
                right: base_win.left + sw,
                bottom: base_win.top + sh,
            }
        };
        return (dest, anchor);
    }

    let best_rc = match lv_rc.filter(|&r| valid(r)) {
        Some(lv) => {
            let lv_area = ((lv.right - lv.left) as i64) * ((lv.bottom - lv.top) as i64);
            let win_area = ((base_win.right - base_win.left) as i64)
                * ((base_win.bottom - base_win.top) as i64);
            if lv_area >= win_area {
                lv
            } else {
                base_win
            }
        }
        None => base_win,
    };
    let dest = RECT {
        left: 0,
        top: 0,
        right: (best_rc.right - best_rc.left).max(1),
        bottom: (best_rc.bottom - best_rc.top).max(1),
    };
    (dest, best_rc)
}

/// Collects a full multi-monitor, wallpaper, Progman/WorkerW, and desktop-icons diagnostic snapshot.
pub fn collect_backdrop_diag_lines() -> Vec<String> {
    let _dpi = crate::geometry::DpiContextGuard::enter_pm_v2();
    let vscreen = query_virtual_screen();
    let virtual_rect = vscreen_to_rect(vscreen);
    let mut lines = crate::wallpaper::collect_wallpaper_diag_lines(virtual_rect);

    // SAFETY: Inspecting Progman / WorkerW / SHELLDLL_DefView / SysListView32 hierarchy under PMv2.
    unsafe {
        let progman = FindWindowW(w!("Progman"), None).unwrap_or_default();
        if !progman.0.is_null() {
            let mut rc = RECT::default();
            let _ = GetWindowRect(progman, &mut rc);
            let has_def = FindWindowExW(progman, None, w!("SHELLDLL_DefView"), None)
                .ok()
                .is_some_and(|h| !h.0.is_null());
            let lv = query_desktop_listview_rect(progman);
            lines.push(format!(
                "Progman=0x{:X} vis={} rect=({},{})..({},{}) has_defview={} listview={lv:?}",
                progman.0 as usize,
                IsWindowVisible(progman).as_bool(),
                rc.left,
                rc.top,
                rc.right,
                rc.bottom,
                has_def
            ));
        } else {
            lines.push("Progman=none".to_string());
        }

        let mut cur = HWND::default();
        let mut idx = 0usize;
        for _ in 0..64 {
            let Ok(next) = FindWindowExW(None, cur, w!("WorkerW"), None) else {
                break;
            };
            if next.0.is_null() {
                break;
            }
            cur = next;
            let vis = IsWindowVisible(next).as_bool();
            let has_def = FindWindowExW(next, None, w!("SHELLDLL_DefView"), None)
                .ok()
                .is_some_and(|h| !h.0.is_null());
            if vis || has_def {
                let mut rc = RECT::default();
                let _ = GetWindowRect(next, &mut rc);
                let lv = if has_def {
                    query_desktop_listview_rect(next)
                } else {
                    None
                };
                lines.push(format!(
                    "WorkerW[{idx}]=0x{:X} vis={vis} rect=({},{})..({},{}) has_defview={has_def} listview={lv:?}",
                    next.0 as usize, rc.left, rc.top, rc.right, rc.bottom
                ));
                idx += 1;
            }
        }
        let chosen = find_desktop_shell_hwnd();
        lines.push(format!(
            "selected_desktop_shell_hwnd={}",
            chosen.map_or_else(|| "none".to_string(), |h| format!("0x{:X}", h.0 as usize))
        ));
    }

    lines
}

type LayerClipKey = ((i32, i32), (u32, u32), (i32, i32, i32, i32), i32);

struct LiveWpLayer {
    visual: IDCompositionVisual2,
    thumb: isize,
    hwnd: HWND,
    rect: RECT,
}

pub struct Win10SharedVisualBackdrop {
    update_flags: u32,
    use_unit_scale: bool,
    attached_hwnd: Option<HWND>,
    target_hwnd: Option<HWND>,
    api: Option<DwmSharedVisualApi>,
    container: Option<IDCompositionVisual2>,
    composite_layer: Option<IDCompositionVisual2>,
    composite_effects: Option<EffectChain>,

    wallpaper_wrapper: Option<IDCompositionVisual2>,
    wallpaper_visual: Option<IDCompositionVisual2>,
    wallpaper_scale: Option<IDCompositionScaleTransform>,

    live_wp_layers: Vec<LiveWpLayer>,

    desktop_visual: Option<IDCompositionVisual2>,
    desktop_thumb: isize,
    desktop_hwnd: Option<HWND>,
    desktop_rect: Option<RECT>,
    desktop_src_size_verified: bool,

    shared_visual: Option<IDCompositionVisual2>,
    thumb: isize,

    cached_vscreen: Option<(i32, i32, i32, i32)>,
    last_blur_radius: f32,
    last_client_origin: (i32, i32),
    last_client_size: (u32, u32),
    last_virtual_rect: Option<RECT>,
    last_excludes: Vec<isize>,
    last_below_signature: u64,
    last_clip_key: Option<LayerClipKey>,
    wallpaper_rect: Option<RECT>,
    wallpaper_has_image: bool,
}

impl Win10SharedVisualBackdrop {
    pub fn new(update_flags: u32, use_unit_scale: bool) -> Self {
        Self {
            update_flags,
            use_unit_scale,
            attached_hwnd: None,
            target_hwnd: None,
            api: None,
            container: None,
            composite_layer: None,
            composite_effects: None,
            wallpaper_wrapper: None,
            wallpaper_visual: None,
            wallpaper_scale: None,
            live_wp_layers: Vec::new(),
            desktop_visual: None,
            desktop_thumb: 0,
            desktop_hwnd: None,
            desktop_rect: None,
            desktop_src_size_verified: false,
            shared_visual: None,
            thumb: 0,
            cached_vscreen: None,
            last_blur_radius: 28.0,
            last_client_origin: (0, 0),
            last_client_size: (1, 1),
            last_virtual_rect: None,
            last_excludes: Vec::new(),
            last_below_signature: 0,
            last_clip_key: None,
            wallpaper_rect: None,
            wallpaper_has_image: false,
        }
    }

    fn bind_wallpaper(
        &mut self,
        ctx: &GlassGraphicsContext,
        virtual_rect: RECT,
        force_refresh: bool,
    ) -> Result<(), GlassError> {
        let Some(wp_visual) = &self.wallpaper_visual else {
            return Ok(());
        };
        let Some(wp_scale) = &self.wallpaper_scale else {
            return Ok(());
        };
        let wp = ctx.wallpaper_surface(virtual_rect, force_refresh)?;
        let vw = (virtual_rect.right - virtual_rect.left).max(1) as f32;
        let vh = (virtual_rect.bottom - virtual_rect.top).max(1) as f32;
        let sx = vw / (wp.surface_size.0.max(1) as f32);
        let sy = vh / (wp.surface_size.1.max(1) as f32);
        // SAFETY: Binding cached wallpaper `IDCompositionSurface` and scale transform to `wallpaper_visual`.
        unsafe {
            wp_visual.SetContent(&wp.surface)?;
            wp_scale.SetScaleX2(sx)?;
            wp_scale.SetScaleY2(sy)?;
        }
        self.wallpaper_rect = Some(virtual_rect);
        self.wallpaper_has_image = wp.has_image;
        Ok(())
    }

    fn rebind_live_wallpaper_visual(
        &mut self,
        ctx: &GlassGraphicsContext,
        hwnd: HWND,
        virtual_rect: RECT,
        force_rebind: bool,
    ) -> bool {
        let Some(api) = self.api else {
            return false;
        };
        let Some(composite_layer) = &self.composite_layer else {
            return false;
        };
        let Some(wp_wrapper) = &self.wallpaper_wrapper else {
            return false;
        };

        let detected = crate::wallpaper::find_live_wallpaper_workerws();
        let same_hosts = !force_rebind
            && detected.len() == self.live_wp_layers.len()
            && detected
                .iter()
                .zip(self.live_wp_layers.iter())
                .all(|(h, l)| h.hwnd == l.hwnd);

        if same_hosts {
            let mut changed = false;
            for (live, layer) in detected.iter().zip(self.live_wp_layers.iter_mut()) {
                let src_size = query_thumb_source_size(layer.thumb);
                let (dest_rc, anchor_rc) =
                    compute_desktop_thumb_dest_and_rect(live.rect, None, src_size, virtual_rect);
                if layer.rect != anchor_rc {
                    layer.rect = anchor_rc;
                    let props = DWM_THUMBNAIL_PROPERTIES {
                        dwFlags: DWM_TNP_RECTDESTINATION | DWM_TNP_SOURCECLIENTAREAONLY,
                        rcDestination: dest_rc,
                        fSourceClientAreaOnly: BOOL(0),
                        ..Default::default()
                    };
                    // SAFETY: Updating `#147` live wallpaper thumbnail destination dimensions.
                    unsafe {
                        let _ = DwmUpdateThumbnailProperties(layer.thumb, &props);
                    }
                    self.last_clip_key = None;
                    changed = true;
                }
            }
            return changed;
        }

        let had_prev = !self.live_wp_layers.is_empty();
        for old in self.live_wp_layers.drain(..) {
            // SAFETY: Removing stale live wallpaper `#147` visual from `composite_layer`.
            unsafe {
                let _ = composite_layer.RemoveVisual(&old.visual);
            }
            if old.thumb != 0 {
                api.unregister_thumbnail(old.thumb);
            }
        }

        if detected.is_empty() {
            return had_prev;
        }

        let mut prev_vis: IDCompositionVisual2 = wp_wrapper.clone();
        for live in detected {
            let (init_dest, _) =
                compute_desktop_thumb_dest_and_rect(live.rect, None, None, virtual_rect);
            let props = DWM_THUMBNAIL_PROPERTIES {
                dwFlags: DWM_TNP_VISIBLE
                    | DWM_TNP_RECTDESTINATION
                    | DWM_TNP_OPACITY
                    | DWM_TNP_SOURCECLIENTAREAONLY,
                rcDestination: init_dest,
                opacity: 255,
                fVisible: true.into(),
                fSourceClientAreaOnly: BOOL(0),
                ..Default::default()
            };
            let created = [2u32, 0u32, 1u32].into_iter().find_map(|flags| {
                api.create_single_thumbnail_visual(
                    hwnd,
                    live.hwnd,
                    flags,
                    &props,
                    ctx.desktop_device(),
                )
                .ok()
            });
            if let Some((live_vis, l_thumb)) = created {
                let src_size = query_thumb_source_size(l_thumb);
                let (exact_dest, exact_anchor) =
                    compute_desktop_thumb_dest_and_rect(live.rect, None, src_size, virtual_rect);
                if exact_dest != init_dest {
                    let upd = DWM_THUMBNAIL_PROPERTIES {
                        dwFlags: DWM_TNP_RECTDESTINATION | DWM_TNP_SOURCECLIENTAREAONLY,
                        rcDestination: exact_dest,
                        fSourceClientAreaOnly: BOOL(0),
                        ..Default::default()
                    };
                    // SAFETY: Aligning live wallpaper `#147` thumbnail 1:1 with `DwmQueryThumbnailSourceSize`.
                    unsafe {
                        let _ = DwmUpdateThumbnailProperties(l_thumb, &upd);
                    }
                }
                // SAFETY: Inserting each live wallpaper visual directly above the previous wallpaper layer.
                let add_ok = unsafe { composite_layer.AddVisual(&live_vis, true, &prev_vis) };
                if add_ok.is_ok() {
                    prev_vis = live_vis.clone();
                    self.live_wp_layers.push(LiveWpLayer {
                        visual: live_vis,
                        thumb: l_thumb,
                        hwnd: live.hwnd,
                        rect: exact_anchor,
                    });
                    self.last_clip_key = None;
                } else {
                    api.unregister_thumbnail(l_thumb);
                }
            }
        }
        had_prev || !self.live_wp_layers.is_empty()
    }

    fn rebind_desktop_icons_visual(
        &mut self,
        ctx: &GlassGraphicsContext,
        hwnd: HWND,
        virtual_rect: RECT,
        force_rebind: bool,
    ) -> bool {
        let Some(api) = self.api else {
            return false;
        };
        let Some(composite_layer) = &self.composite_layer else {
            return false;
        };
        let Some(ref_below) = self
            .live_wp_layers
            .last()
            .map(|l| &l.visual)
            .or(self.wallpaper_wrapper.as_ref())
        else {
            return false;
        };

        let next_src = find_desktop_shell_hwnd();
        if !force_rebind && next_src == self.desktop_hwnd && self.desktop_thumb != 0 {
            if let Some(desk_src) = next_src {
                let win_rc = query_window_rect_or_vscreen(desk_src, virtual_rect);
                let lv_rc = query_desktop_listview_rect(desk_src);
                let src_size = query_thumb_source_size(self.desktop_thumb);
                self.desktop_src_size_verified = src_size.is_some();
                let (dest_rc, anchor_rc) =
                    compute_desktop_thumb_dest_and_rect(win_rc, lv_rc, src_size, virtual_rect);
                if self.desktop_rect != Some(anchor_rc) {
                    self.desktop_rect = Some(anchor_rc);
                    let props = DWM_THUMBNAIL_PROPERTIES {
                        dwFlags: DWM_TNP_RECTDESTINATION | DWM_TNP_SOURCECLIENTAREAONLY,
                        rcDestination: dest_rc,
                        fSourceClientAreaOnly: BOOL(0),
                        ..Default::default()
                    };
                    // SAFETY: Updating `#147` desktop thumbnail destination dimensions to match real DWM source size.
                    unsafe {
                        let _ = DwmUpdateThumbnailProperties(self.desktop_thumb, &props);
                    }
                    self.last_clip_key = None;
                    return true;
                }
            }
            return false;
        }

        // Remove previous desktop visual/thumbnail on monitor change or Progman <-> WorkerW switch.
        if let Some(old_vis) = self.desktop_visual.take() {
            // SAFETY: Removing stale `#147` visual from `composite_layer`.
            unsafe {
                let _ = composite_layer.RemoveVisual(&old_vis);
            }
        }
        if self.desktop_thumb != 0 {
            api.unregister_thumbnail(self.desktop_thumb);
            self.desktop_thumb = 0;
        }
        self.desktop_hwnd = None;
        self.desktop_rect = None;
        self.desktop_src_size_verified = false;

        let Some(desk_src) = next_src else {
            return true;
        };
        let win_rc = query_window_rect_or_vscreen(desk_src, virtual_rect);
        let lv_rc = query_desktop_listview_rect(desk_src);
        let (init_dest, _) = compute_desktop_thumb_dest_and_rect(win_rc, lv_rc, None, virtual_rect);
        let props = DWM_THUMBNAIL_PROPERTIES {
            dwFlags: DWM_TNP_VISIBLE
                | DWM_TNP_RECTDESTINATION
                | DWM_TNP_OPACITY
                | DWM_TNP_SOURCECLIENTAREAONLY,
            rcDestination: init_dest,
            opacity: 255,
            fVisible: true.into(),
            fSourceClientAreaOnly: BOOL(0),
            ..Default::default()
        };
        let created_147 = [2u32, 0u32, 1u32].into_iter().find_map(|flags| {
            api.create_single_thumbnail_visual(hwnd, desk_src, flags, &props, ctx.desktop_device())
                .ok()
        });
        if let Some((desk_vis, d_thumb)) = created_147 {
            let src_size = query_thumb_source_size(d_thumb);
            let (exact_dest, exact_anchor) =
                compute_desktop_thumb_dest_and_rect(win_rc, lv_rc, src_size, virtual_rect);
            if exact_dest != init_dest {
                let upd = DWM_THUMBNAIL_PROPERTIES {
                    dwFlags: DWM_TNP_RECTDESTINATION | DWM_TNP_SOURCECLIENTAREAONLY,
                    rcDestination: exact_dest,
                    fSourceClientAreaOnly: BOOL(0),
                    ..Default::default()
                };
                // SAFETY: Updating `#147` desktop thumbnail destination to 1:1 DWM source size.
                unsafe {
                    let _ = DwmUpdateThumbnailProperties(d_thumb, &upd);
                }
            }
            // SAFETY: Adding `#147` desktop thumbnail visual inside `composite_layer` right above wallpaper/live-wallpaper.
            let add_ok = unsafe { composite_layer.AddVisual(&desk_vis, true, ref_below) };
            if add_ok.is_ok() {
                self.desktop_visual = Some(desk_vis);
                self.desktop_thumb = d_thumb;
                self.desktop_hwnd = Some(desk_src);
                self.desktop_rect = Some(exact_anchor);
                self.desktop_src_size_verified = src_size.is_some();
                self.last_clip_key = None;
            } else {
                api.unregister_thumbnail(d_thumb);
            }
        }
        true
    }

    fn update_all_layer_clips(&mut self, vscreen: (i32, i32, i32, i32)) -> Result<bool, GlassError> {
        let blur_tenths = (self.last_blur_radius * 10.0).round() as i32;
        let clip_key = (
            self.last_client_origin,
            self.last_client_size,
            vscreen,
            blur_tenths,
        );
        if self.last_clip_key == Some(clip_key) {
            return Ok(false);
        }

        let Some(container) = &self.container else {
            return Ok(false);
        };
        let cw = self.last_client_size.0.max(1) as f32;
        let ch = self.last_client_size.1.max(1) as f32;
        let container_clip = D2D_RECT_F {
            left: 0.0,
            top: 0.0,
            right: cw,
            bottom: ch,
        };
        // SAFETY: Clipping `container` to exact window dimensions.
        unsafe {
            container.SetClip2(&container_clip)?;
        }

        let virtual_rect = vscreen_to_rect(vscreen);
        if let Some(wp_wrapper) = &self.wallpaper_wrapper {
            apply_layer_offset_and_roi(
                wp_wrapper,
                self.last_client_origin,
                self.last_client_size,
                virtual_rect,
                self.last_blur_radius,
            )?;
        }
        for layer in &self.live_wp_layers {
            apply_layer_offset_and_roi(
                &layer.visual,
                self.last_client_origin,
                self.last_client_size,
                layer.rect,
                self.last_blur_radius,
            )?;
        }
        if let Some(desk_vis) = &self.desktop_visual {
            let desk_rc = self.desktop_rect.unwrap_or(virtual_rect);
            apply_layer_offset_and_roi(
                desk_vis,
                self.last_client_origin,
                self.last_client_size,
                desk_rc,
                self.last_blur_radius,
            )?;
        }
        if let Some(shared) = &self.shared_visual {
            apply_layer_offset_and_roi(
                shared,
                self.last_client_origin,
                self.last_client_size,
                virtual_rect,
                self.last_blur_radius,
            )?;
        }
        self.last_clip_key = Some(clip_key);
        Ok(true)
    }
}

impl Drop for Win10SharedVisualBackdrop {
    fn drop(&mut self) {
        self.detach();
    }
}

impl BackdropProvider for Win10SharedVisualBackdrop {
    fn kind(&self) -> &'static str {
        "Win10SharedVisual"
    }

    fn attach(
        &mut self,
        ctx: &GlassGraphicsContext,
        container: &IDCompositionVisual2,
        hwnd: HWND,
        target_hwnd: HWND,
    ) -> Result<(), GlassError> {
        self.detach();
        self.target_hwnd = Some(target_hwnd);

        // SAFETY: Marking `hwnd` excluded from live preview (`DWMWA_EXCLUDED_FROM_PEEK = 1`) and flushing DWM
        // so `uDWM!CWindowData` syncs bit 7 before `#163`/`#164`/`#147` run.
        unsafe {
            let excluded = BOOL(1);
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_EXCLUDED_FROM_PEEK,
                &excluded as *const BOOL as *const _,
                std::mem::size_of::<BOOL>() as u32,
            );
            let _ = DwmFlush();
        }
        self.attached_hwnd = Some(hwnd);

        let api = DwmSharedVisualApi::load().map_err(GlassError::Dwm)?;
        let (shared_visual, thumb) = api
            .create_shared_visual(hwnd, ctx.desktop_device())
            .map_err(|hr| GlassError::Dwm(format!("ordinal #163 failed: {}", format_hr(hr))))?;

        let composite_effects = match EffectChain::new(ctx) {
            Ok(e) => e,
            Err(err) => {
                api.unregister_thumbnail(thumb);
                return Err(err);
            }
        };

        // SAFETY: Building a single consolidated `composite_layer` with ONE `EffectChain`
        // (`Blur -> Saturation -> ColorMatrix`) wrapping wallpaper -> desktop icons -> `#163` live windows.
        let (composite_layer, wallpaper_wrapper, wallpaper_visual, wallpaper_scale) = unsafe {
            let dev = ctx.desktop_device();
            let comp: IDCompositionVisual2 = dev.CreateVisual()?;
            comp.SetEffect(&composite_effects.color)?;

            let wp_wrapper: IDCompositionVisual2 = dev.CreateVisual()?;
            let wp_visual: IDCompositionVisual2 = dev.CreateVisual()?;
            let wp_scale = dev.CreateScaleTransform()?;
            wp_visual.SetTransform(&wp_scale)?;
            wp_wrapper.AddVisual(&wp_visual, false, None)?;
            comp.AddVisual(&wp_wrapper, false, None)?;
            container.AddVisual(&comp, false, None)?;
            (comp, wp_wrapper, wp_visual, wp_scale)
        };

        let vscreen = query_virtual_screen();
        let fallback_vrect = vscreen_to_rect(vscreen);

        // Attach `#163` above `wallpaper_wrapper` (desktop icons `#147` inserted between them right below).
        // SAFETY: Adding `#163` to `composite_layer` and committing once on the still-hidden `backdrop_hwnd`
        // so DWM creates the shared visual slot before `#164` runs (zero flash of empty wallpaper).
        let attach_res = unsafe {
            composite_layer
                .AddVisual(&shared_visual, true, &wallpaper_wrapper)
                .and_then(|()| ctx.desktop_device().Commit())
        };
        if let Err(err) = attach_res {
            // SAFETY: Cleaning up visuals if initial DComp attachment fails.
            unsafe {
                let _ = composite_layer.RemoveVisual(&wallpaper_wrapper);
                let _ = container.RemoveVisual(&composite_layer);
            }
            api.unregister_thumbnail(thumb);
            return Err(err.into());
        }

        // SAFETY: Waiting for DComp commit completion so `#164` succeeds on the first try.
        unsafe {
            let _ = ctx.desktop_device().WaitForCommitCompletion();
        }

        self.api = Some(api);
        self.container = Some(container.clone());
        self.composite_layer = Some(composite_layer);
        self.composite_effects = Some(composite_effects);
        self.wallpaper_wrapper = Some(wallpaper_wrapper);
        self.wallpaper_visual = Some(wallpaper_visual);
        self.wallpaper_scale = Some(wallpaper_scale);
        self.live_wp_layers.clear();
        self.desktop_visual = None;
        self.desktop_thumb = 0;
        self.desktop_hwnd = None;
        self.desktop_rect = None;
        self.desktop_src_size_verified = false;
        self.shared_visual = Some(shared_visual);
        self.thumb = thumb;

        self.rebind_live_wallpaper_visual(ctx, hwnd, fallback_vrect, true);
        self.rebind_desktop_icons_visual(ctx, hwnd, fallback_vrect, true);

        self.cached_vscreen = Some(vscreen);
        self.last_virtual_rect = None;
        self.last_excludes.clear();
        self.last_below_signature = 0;
        self.last_clip_key = None;
        self.wallpaper_rect = None;
        self.wallpaper_has_image = false;
        Ok(())
    }

    fn sync_geometry(
        &mut self,
        ctx: &GlassGraphicsContext,
        hwnd: HWND,
        client_origin: (i32, i32),
        client_size: (u32, u32),
        refresh_z_order: bool,
        refresh_monitors: bool,
    ) -> Result<bool, GlassError> {
        let Some(api) = self.api else {
            return Ok(false);
        };
        if self.shared_visual.is_none() {
            return Ok(false);
        }

        let mut dirty = false;
        let vscreen = query_virtual_screen();
        let monitors_changed = refresh_monitors || self.cached_vscreen != Some(vscreen);
        self.cached_vscreen = Some(vscreen);
        let (vx, vy, vw, vh) = vscreen;
        let virtual_rect = RECT {
            left: vx,
            top: vy,
            right: vx + vw,
            bottom: vy + vh,
        };

        self.last_client_origin = client_origin;
        self.last_client_size = client_size;

        if (monitors_changed || self.wallpaper_rect != Some(virtual_rect))
            && self
                .bind_wallpaper(ctx, virtual_rect, monitors_changed)
                .is_ok()
        {
            dirty = true;
        }

        if monitors_changed
            && self.rebind_live_wallpaper_visual(ctx, hwnd, virtual_rect, true)
        {
            dirty = true;
        }

        if (monitors_changed
            || self.desktop_thumb == 0
            || (refresh_z_order && !self.desktop_src_size_verified))
            && self.rebind_desktop_icons_visual(ctx, hwnd, virtual_rect, monitors_changed)
        {
            dirty = true;
        }

        if self.update_all_layer_clips(vscreen)? {
            dirty = true;
        }

        if refresh_z_order || self.last_virtual_rect != Some(virtual_rect) {
            let z_anchor = self
                .target_hwnd
                .filter(|h| !h.0.is_null())
                .unwrap_or(hwnd);
            let above = collect_above_visible_hwnds(z_anchor);
            let mut above_raw: Vec<isize> = above.iter().map(|h| h.0 as isize).collect();
            if z_anchor != hwnd {
                above_raw.push(z_anchor.0 as isize);
            }
            let excludes_raw = build_exclude_list(hwnd.0 as isize, &above_raw);
            let target_rect = RECT {
                left: client_origin.0,
                top: client_origin.1,
                right: client_origin.0 + client_size.0 as i32,
                bottom: client_origin.1 + client_size.1 as i32,
            };
            let below_sig = compute_below_window_signature_for_rect(z_anchor, hwnd, target_rect);

            if self.last_virtual_rect != Some(virtual_rect)
                || self.last_excludes != excludes_raw
                || self.last_below_signature != below_sig
            {
                let (src_rect, dest_size) =
                    compute_shared_visual_src_and_dest(virtual_rect, self.use_unit_scale);

                let exclude_hwnds: Vec<HWND> = excludes_raw
                    .iter()
                    .map(|&raw| HWND(raw as *mut c_void))
                    .collect();

                let mut updated = api.update_shared_visual(
                    self.thumb,
                    &[],
                    &exclude_hwnds,
                    src_rect,
                    dest_size,
                    self.update_flags,
                );

                // Resilient fallback: if uDWM rejects an ephemeral window in `above`, retry with `[hwnd, target]` then `[hwnd]`.
                let mut used_excludes = excludes_raw;
                if updated.is_err() {
                    let target_raw = self.target_hwnd.map(|h| h.0 as isize).unwrap_or(0);
                    let minimal_raw = build_exclude_list(hwnd.0 as isize, &[target_raw]);
                    let minimal_hwnds: Vec<HWND> = minimal_raw
                        .iter()
                        .map(|&raw| HWND(raw as *mut c_void))
                        .collect();
                    updated = api.update_shared_visual(
                        self.thumb,
                        &[],
                        &minimal_hwnds,
                        src_rect,
                        dest_size,
                        self.update_flags,
                    );
                    if updated.is_ok() {
                        used_excludes = minimal_raw;
                    } else {
                        let self_only = [hwnd];
                        updated = api.update_shared_visual(
                            self.thumb,
                            &[],
                            &self_only,
                            src_rect,
                            dest_size,
                            self.update_flags,
                        );
                        if updated.is_ok() {
                            used_excludes = vec![hwnd.0 as isize];
                        }
                    }
                }

                if let Err(hr) = updated {
                    self.last_excludes.clear();
                    self.last_below_signature = 0;
                    return Err(GlassError::Dwm(format!(
                        "ordinal #164 failed: {}",
                        format_hr(hr)
                    )));
                }
                self.last_virtual_rect = Some(virtual_rect);
                self.last_excludes = used_excludes;
                self.last_below_signature = below_sig;
                dirty = true;
            }
        }

        Ok(dirty)
    }

    fn apply_effects(
        &mut self,
        ctx: Option<&GlassGraphicsContext>,
        blur_radius: f32,
        saturation: f32,
        color_scale: f32,
        luminosity_lift: f32,
        animate_ms: Option<u32>,
    ) -> Result<(), GlassError> {
        self.last_blur_radius = blur_radius.clamp(0.0, 60.0);
        if let Some(effects) = &mut self.composite_effects {
            effects.apply(ctx, blur_radius, saturation, color_scale, luminosity_lift, animate_ms)?;
        }
        if let Some(vscreen) = self.cached_vscreen {
            let _ = self.update_all_layer_clips(vscreen)?;
        }
        Ok(())
    }

    fn refresh_wallpaper(&mut self, ctx: &GlassGraphicsContext) -> Result<(), GlassError> {
        let vscreen = self.cached_vscreen.unwrap_or_else(query_virtual_screen);
        let virtual_rect = vscreen_to_rect(vscreen);
        if let Some(attached) = self.attached_hwnd {
            let _ = self.rebind_live_wallpaper_visual(ctx, attached, virtual_rect, false);
        }
        self.bind_wallpaper(ctx, virtual_rect, true)
    }

    fn has_wallpaper_image(&self) -> bool {
        self.wallpaper_has_image
    }

    fn has_desktop_icons_layer(&self) -> bool {
        self.desktop_visual.is_some()
    }

    fn detach(&mut self) {
        if let Some(container) = &self.container {
            // SAFETY: Removing consolidated `composite_layer` and its child visuals cleanly.
            unsafe {
                if let Some(comp) = &self.composite_layer {
                    if let Some(shared) = &self.shared_visual {
                        let _ = comp.RemoveVisual(shared);
                    }
                    if let Some(desk) = &self.desktop_visual {
                        let _ = comp.RemoveVisual(desk);
                    }
                    for live in &self.live_wp_layers {
                        let _ = comp.RemoveVisual(&live.visual);
                    }
                    if let Some(wp_wrapper) = &self.wallpaper_wrapper {
                        if let Some(wp) = &self.wallpaper_visual {
                            let _ = wp_wrapper.RemoveVisual(wp);
                        }
                        let _ = comp.RemoveVisual(wp_wrapper);
                    }
                    let _ = container.RemoveVisual(comp);
                }
            }
        }
        if let Some(api) = self.api {
            if self.thumb != 0 {
                api.unregister_thumbnail(self.thumb);
            }
            if self.desktop_thumb != 0 {
                api.unregister_thumbnail(self.desktop_thumb);
            }
            for live in &self.live_wp_layers {
                if live.thumb != 0 {
                    api.unregister_thumbnail(live.thumb);
                }
            }
        }
        if let Some(hwnd) = self.attached_hwnd.take() {
            // SAFETY: Restoring `DWMWA_EXCLUDED_FROM_PEEK` on detach.
            unsafe {
                let excluded = BOOL(0);
                let _ = DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_EXCLUDED_FROM_PEEK,
                    &excluded as *const BOOL as *const _,
                    std::mem::size_of::<BOOL>() as u32,
                );
            }
        }
        self.thumb = 0;
        self.desktop_thumb = 0;
        self.live_wp_layers.clear();
        self.desktop_hwnd = None;
        self.desktop_rect = None;
        self.desktop_src_size_verified = false;
        self.target_hwnd = None;
        self.shared_visual = None;
        self.desktop_visual = None;
        self.wallpaper_wrapper = None;
        self.wallpaper_visual = None;
        self.wallpaper_scale = None;
        self.composite_layer = None;
        self.composite_effects = None;
        self.container = None;
        self.last_virtual_rect = None;
        self.last_excludes.clear();
        self.last_below_signature = 0;
        self.last_clip_key = None;
        self.wallpaper_rect = None;
        self.wallpaper_has_image = false;
    }
}

#[derive(Default)]
pub struct Win11HostBackdrop {
    attached_hwnd: Option<HWND>,
}

impl BackdropProvider for Win11HostBackdrop {
    fn kind(&self) -> &'static str {
        "Win11HostBackdrop"
    }

    fn attach(
        &mut self,
        _ctx: &GlassGraphicsContext,
        _container: &IDCompositionVisual2,
        hwnd: HWND,
        _target_hwnd: HWND,
    ) -> Result<(), GlassError> {
        let enable: u32 = 1;
        // SAFETY: Setting `DWMWA_USE_HOSTBACKDROPBRUSH` (17) on Windows 11+ HWND.
        unsafe {
            let _ = DwmSetWindowAttribute(
                hwnd,
                windows::Win32::Graphics::Dwm::DWMWINDOWATTRIBUTE(DWMWA_USE_HOSTBACKDROPBRUSH as i32),
                &enable as *const u32 as *const _,
                std::mem::size_of::<u32>() as u32,
            );
        }
        self.attached_hwnd = Some(hwnd);
        Ok(())
    }

    fn sync_geometry(
        &mut self,
        _ctx: &GlassGraphicsContext,
        _hwnd: HWND,
        _client_origin: (i32, i32),
        _client_size: (u32, u32),
        _refresh_z_order: bool,
        _refresh_monitors: bool,
    ) -> Result<bool, GlassError> {
        Ok(false)
    }

    fn apply_effects(
        &mut self,
        _ctx: Option<&GlassGraphicsContext>,
        _blur_radius: f32,
        _saturation: f32,
        _color_scale: f32,
        _luminosity_lift: f32,
        _animate_ms: Option<u32>,
    ) -> Result<(), GlassError> {
        Ok(())
    }

    fn detach(&mut self) {
        if let Some(hwnd) = self.attached_hwnd.take() {
            let disable: u32 = 0;
            // SAFETY: Restoring `DWMWA_USE_HOSTBACKDROPBRUSH` to 0 on detach.
            unsafe {
                let _ = DwmSetWindowAttribute(
                    hwnd,
                    windows::Win32::Graphics::Dwm::DWMWINDOWATTRIBUTE(
                        DWMWA_USE_HOSTBACKDROPBRUSH as i32,
                    ),
                    &disable as *const u32 as *const _,
                    std::mem::size_of::<u32>() as u32,
                );
            }
        }
    }
}

#[derive(Default)]
pub struct FrostedFallbackBackdrop {
    container: Option<IDCompositionVisual2>,
    wallpaper_wrapper: Option<IDCompositionVisual2>,
    wallpaper_visual: Option<IDCompositionVisual2>,
    wallpaper_scale: Option<IDCompositionScaleTransform>,
    effects: Option<EffectChain>,
    cached_vscreen: Option<(i32, i32, i32, i32)>,
    last_blur_radius: f32,
    last_client_origin: (i32, i32),
    last_client_size: (u32, u32),
    wallpaper_rect: Option<RECT>,
    wallpaper_has_image: bool,
}

impl FrostedFallbackBackdrop {
    fn bind_wallpaper(
        &mut self,
        ctx: &GlassGraphicsContext,
        virtual_rect: RECT,
        force_refresh: bool,
    ) -> Result<(), GlassError> {
        let Some(wp_visual) = &self.wallpaper_visual else {
            return Ok(());
        };
        let Some(wp_scale) = &self.wallpaper_scale else {
            return Ok(());
        };
        let wp = ctx.wallpaper_surface(virtual_rect, force_refresh)?;
        let vw = (virtual_rect.right - virtual_rect.left).max(1) as f32;
        let vh = (virtual_rect.bottom - virtual_rect.top).max(1) as f32;
        let sx = vw / (wp.surface_size.0.max(1) as f32);
        let sy = vh / (wp.surface_size.1.max(1) as f32);
        // SAFETY: Binding cached wallpaper `IDCompositionSurface` and scale transform in fallback mode.
        unsafe {
            wp_visual.SetContent(&wp.surface)?;
            wp_scale.SetScaleX2(sx)?;
            wp_scale.SetScaleY2(sy)?;
        }
        self.wallpaper_rect = Some(virtual_rect);
        self.wallpaper_has_image = wp.has_image;
        Ok(())
    }

    fn update_clips(&self, vscreen: (i32, i32, i32, i32)) -> Result<(), GlassError> {
        let Some(container) = &self.container else {
            return Ok(());
        };
        let cw = self.last_client_size.0.max(1) as f32;
        let ch = self.last_client_size.1.max(1) as f32;
        let container_clip = D2D_RECT_F {
            left: 0.0,
            top: 0.0,
            right: cw,
            bottom: ch,
        };
        // SAFETY: Clipping fallback container to window dimensions.
        unsafe {
            container.SetClip2(&container_clip)?;
        }
        if let Some(wp_wrapper) = &self.wallpaper_wrapper {
            apply_layer_offset_and_roi(
                wp_wrapper,
                self.last_client_origin,
                self.last_client_size,
                vscreen_to_rect(vscreen),
                self.last_blur_radius,
            )?;
        }
        Ok(())
    }
}

impl Drop for FrostedFallbackBackdrop {
    fn drop(&mut self) {
        self.detach();
    }
}

impl BackdropProvider for FrostedFallbackBackdrop {
    fn kind(&self) -> &'static str {
        "FrostedFallback"
    }

    fn attach(
        &mut self,
        ctx: &GlassGraphicsContext,
        container: &IDCompositionVisual2,
        _hwnd: HWND,
        _target_hwnd: HWND,
    ) -> Result<(), GlassError> {
        self.detach();
        let effects = EffectChain::new(ctx)?;
        // SAFETY: Creating blurred wallpaper wrapper visual for fallback mode.
        let (wallpaper_wrapper, wallpaper_visual, wallpaper_scale) = unsafe {
            let dev = ctx.desktop_device();
            let wp_wrapper: IDCompositionVisual2 = dev.CreateVisual()?;
            let wp_visual: IDCompositionVisual2 = dev.CreateVisual()?;
            let wp_scale = dev.CreateScaleTransform()?;
            wp_visual.SetTransform(&wp_scale)?;
            wp_wrapper.SetEffect(&effects.color)?;
            wp_wrapper.AddVisual(&wp_visual, false, None)?;
            container.AddVisual(&wp_wrapper, false, None)?;
            (wp_wrapper, wp_visual, wp_scale)
        };
        self.container = Some(container.clone());
        self.wallpaper_wrapper = Some(wallpaper_wrapper);
        self.wallpaper_visual = Some(wallpaper_visual);
        self.wallpaper_scale = Some(wallpaper_scale);
        self.effects = Some(effects);
        self.last_blur_radius = 28.0;
        Ok(())
    }

    fn sync_geometry(
        &mut self,
        ctx: &GlassGraphicsContext,
        _hwnd: HWND,
        client_origin: (i32, i32),
        client_size: (u32, u32),
        _refresh_z_order: bool,
        refresh_monitors: bool,
    ) -> Result<bool, GlassError> {
        let vscreen = query_virtual_screen();
        let monitors_changed = refresh_monitors || self.cached_vscreen != Some(vscreen);
        self.cached_vscreen = Some(vscreen);
        let virtual_rect = vscreen_to_rect(vscreen);
        let geom_changed =
            self.last_client_origin != client_origin || self.last_client_size != client_size;
        self.last_client_origin = client_origin;
        self.last_client_size = client_size;

        let mut dirty = geom_changed || monitors_changed;
        if monitors_changed || self.wallpaper_rect != Some(virtual_rect) {
            let _ = self.bind_wallpaper(ctx, virtual_rect, monitors_changed);
            dirty = true;
        }
        if dirty {
            self.update_clips(vscreen)?;
        }
        Ok(dirty)
    }

    fn apply_effects(
        &mut self,
        ctx: Option<&GlassGraphicsContext>,
        blur_radius: f32,
        saturation: f32,
        color_scale: f32,
        luminosity_lift: f32,
        animate_ms: Option<u32>,
    ) -> Result<(), GlassError> {
        self.last_blur_radius = blur_radius.clamp(0.0, 60.0);
        if let Some(effects) = &mut self.effects {
            effects.apply(ctx, blur_radius, saturation, color_scale, luminosity_lift, animate_ms)?;
        }
        if let Some(vscreen) = self.cached_vscreen {
            self.update_clips(vscreen)?;
        }
        Ok(())
    }

    fn refresh_wallpaper(&mut self, ctx: &GlassGraphicsContext) -> Result<(), GlassError> {
        let vscreen = self.cached_vscreen.unwrap_or_else(query_virtual_screen);
        let virtual_rect = vscreen_to_rect(vscreen);
        self.bind_wallpaper(ctx, virtual_rect, true)
    }

    fn has_wallpaper_image(&self) -> bool {
        self.wallpaper_has_image
    }

    fn detach(&mut self) {
        if let Some(container) = &self.container {
            // SAFETY: Removing wallpaper wrapper and visual from fallback container.
            unsafe {
                if let Some(wp_wrapper) = &self.wallpaper_wrapper {
                    if let Some(wp) = &self.wallpaper_visual {
                        let _ = wp_wrapper.RemoveVisual(wp);
                    }
                    let _ = container.RemoveVisual(wp_wrapper);
                }
            }
        }
        self.wallpaper_visual = None;
        self.wallpaper_scale = None;
        self.wallpaper_wrapper = None;
        self.effects = None;
        self.container = None;
        self.wallpaper_rect = None;
        self.wallpaper_has_image = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_compute_layer_offset_and_roi_primary_and_negative_monitor() {
        let vrect = RECT {
            left: -1920,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        let (ox, oy, roi) = compute_layer_offset_and_roi((-1820, 100), (800, 600), vrect, 28.0);
        assert_eq!(ox, -100.0);
        assert_eq!(oy, -100.0);
        assert_eq!(roi.left, 72.0);
        assert_eq!(roi.top, 72.0);
        assert_eq!(roi.right, 928.0);
        assert_eq!(roi.bottom, 728.0);

        let (ox2, oy2, roi2) = compute_layer_offset_and_roi((3400, 700), (800, 600), vrect, 28.0);
        assert_eq!(ox2, -5320.0);
        assert_eq!(oy2, -700.0);
        assert_eq!(roi2.right, 3840.0);
        assert_eq!(roi2.bottom, 1080.0);
    }

    #[test]
    fn test_shared_visual_src_and_dest_aligns_negative_and_right_monitors() {
        // Left secondary monitor (-1920..0) + primary (0..1920)
        let left_vrect = RECT {
            left: -1920,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        let (src, dst) = compute_shared_visual_src_and_dest(left_vrect, false);
        assert_eq!(src.left, -1920);
        assert_eq!(src.top, 0);
        assert_eq!(dst.cx, 3840);
        assert_eq!(dst.cy, 1080);

        let (ox, oy, _) = compute_layer_offset_and_roi((-1500, 150), (900, 600), left_vrect, 8.0);
        assert_eq!(src.left + (-ox as i32), -1500);
        assert_eq!(src.top + (-oy as i32), 150);

        // Top secondary monitor (y: -1080..0)
        let top_vrect = RECT {
            left: 0,
            top: -1080,
            right: 1920,
            bottom: 1080,
        };
        let (top_src, top_dst) = compute_shared_visual_src_and_dest(top_vrect, false);
        assert_eq!(top_src.left, 0);
        assert_eq!(top_src.top, -1080);
        assert_eq!(top_dst.cx, 1920);
        assert_eq!(top_dst.cy, 2160);
        let (tox, toy, _) = compute_layer_offset_and_roi((300, -800), (800, 500), top_vrect, 8.0);
        assert_eq!(top_src.left + (-tox as i32), 300);
        assert_eq!(top_src.top + (-toy as i32), -800);

        // Right secondary monitor (x: 1920..3840)
        let right_vrect = RECT {
            left: 0,
            top: 0,
            right: 3840,
            bottom: 1080,
        };
        let (right_src, right_dst) = compute_shared_visual_src_and_dest(right_vrect, false);
        assert_eq!(right_src.left, 0);
        assert_eq!(right_dst.cx, 3840);
        let (rox, roy, _) = compute_layer_offset_and_roi((2200, 120), (800, 600), right_vrect, 8.0);
        assert_eq!(right_src.left + (-rox as i32), 2200);
        assert_eq!(right_src.top + (-roy as i32), 120);
    }

    #[test]
    fn test_desktop_thumb_never_stretches_single_monitor_source_across_dual_desktop() {
        let vrect = RECT {
            left: -1920,
            top: 0,
            right: 1366,
            bottom: 1080,
        };
        let desk_win_rc = vrect;
        // Case 1: DWM thumbnail source only reports primary monitor size (1366x768) -> must keep 1:1 dest size.
        let (dest_single, anchor_single) = compute_desktop_thumb_dest_and_rect(
            desk_win_rc,
            Some(vrect),
            Some((1366, 768)),
            vrect,
        );
        assert_eq!(dest_single, RECT { left: 0, top: 0, right: 1366, bottom: 768 });
        assert_eq!(anchor_single.right - anchor_single.left, 1366);
        assert_eq!(anchor_single.bottom - anchor_single.top, 768);

        // Case 2: DWM thumbnail source covers full dual-monitor virtual screen (3286x1080).
        let (dest_dual, anchor_dual) = compute_desktop_thumb_dest_and_rect(
            desk_win_rc,
            Some(vrect),
            Some((3286, 1080)),
            vrect,
        );
        assert_eq!(dest_dual, RECT { left: 0, top: 0, right: 3286, bottom: 1080 });
        assert_eq!(anchor_dual, vrect);
    }
}
