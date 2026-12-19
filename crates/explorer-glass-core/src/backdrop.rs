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
    DwmFlush, DwmSetWindowAttribute, DwmUpdateThumbnailProperties, DWMWA_EXCLUDED_FROM_PEEK,
    DWM_THUMBNAIL_PROPERTIES, DWM_TNP_OPACITY, DWM_TNP_RECTDESTINATION, DWM_TNP_VISIBLE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, FindWindowW, GetSystemMetrics, GetWindowRect, IsWindow, SM_CXVIRTUALSCREEN,
    SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
};

use crate::geometry::{
    build_exclude_list, clamp_roi_clip, collect_above_visible_hwnds, compute_backdrop_offset,
    compute_below_window_signature_excluding,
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
    fn sync_geometry(
        &mut self,
        ctx: &GlassGraphicsContext,
        hwnd: HWND,
        client_origin: (i32, i32),
        client_size: (u32, u32),
        refresh_z_order: bool,
        refresh_monitors: bool,
    ) -> Result<(), GlassError>;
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

pub struct Win10SharedVisualBackdrop {
    update_flags: u32,
    use_unit_scale: bool,
    attached_hwnd: Option<HWND>,
    target_hwnd: Option<HWND>,
    api: Option<DwmSharedVisualApi>,
    container: Option<IDCompositionVisual2>,

    wallpaper_wrapper: Option<IDCompositionVisual2>,
    wallpaper_visual: Option<IDCompositionVisual2>,
    wallpaper_scale: Option<IDCompositionScaleTransform>,
    wallpaper_effects: Option<EffectChain>,

    desktop_visual: Option<IDCompositionVisual2>,
    desktop_thumb: isize,
    desktop_hwnd: Option<HWND>,
    desktop_rect: Option<RECT>,
    desktop_effects: Option<EffectChain>,

    shared_visual: Option<IDCompositionVisual2>,
    thumb: isize,
    shared_effects: Option<EffectChain>,

    cached_vscreen: Option<(i32, i32, i32, i32)>,
    last_blur_radius: f32,
    last_client_origin: (i32, i32),
    last_client_size: (u32, u32),
    last_virtual_rect: Option<RECT>,
    last_excludes: Vec<isize>,
    last_below_signature: u64,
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
            wallpaper_wrapper: None,
            wallpaper_visual: None,
            wallpaper_scale: None,
            wallpaper_effects: None,
            desktop_visual: None,
            desktop_thumb: 0,
            desktop_hwnd: None,
            desktop_rect: None,
            desktop_effects: None,
            shared_visual: None,
            thumb: 0,
            shared_effects: None,
            cached_vscreen: None,
            last_blur_radius: 28.0,
            last_client_origin: (0, 0),
            last_client_size: (1, 1),
            last_virtual_rect: None,
            last_excludes: Vec::new(),
            last_below_signature: 0,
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

    fn update_all_layer_clips(&self, vscreen: (i32, i32, i32, i32)) -> Result<(), GlassError> {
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
        Ok(())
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

        let wallpaper_effects = match EffectChain::new(ctx) {
            Ok(e) => e,
            Err(err) => {
                api.unregister_thumbnail(thumb);
                return Err(err);
            }
        };
        let shared_effects = match EffectChain::new(ctx) {
            Ok(e) => e,
            Err(err) => {
                api.unregister_thumbnail(thumb);
                return Err(err);
            }
        };

        // SAFETY: Building bottom wallpaper wrapper (`wallpaper_wrapper` -> `wallpaper_visual`).
        let (wallpaper_wrapper, wallpaper_visual, wallpaper_scale) = unsafe {
            let dev = ctx.desktop_device();
            let wp_wrapper: IDCompositionVisual2 = dev.CreateVisual()?;
            let wp_visual: IDCompositionVisual2 = dev.CreateVisual()?;
            let wp_scale = dev.CreateScaleTransform()?;
            wp_visual.SetTransform(&wp_scale)?;
            wp_wrapper.SetEffect(&wallpaper_effects.color)?;
            wp_wrapper.AddVisual(&wp_visual, false, None)?;
            container.AddVisual(&wp_wrapper, false, None)?;
            (wp_wrapper, wp_visual, wp_scale)
        };

        // Middle layer: live desktop icons (`#147` on Progman / WorkerW hosting SHELLDLL_DefView).
        let vscreen = query_virtual_screen();
        let fallback_vrect = vscreen_to_rect(vscreen);
        let mut desktop_visual = None;
        let mut desktop_thumb = 0isize;
        let mut desktop_hwnd = None;
        let mut desktop_rect = None;
        let mut desktop_effects = None;

        if let Some(desk_src) = find_desktop_shell_hwnd() {
            let desk_rc = query_window_rect_or_vscreen(desk_src, fallback_vrect);
            let props = DWM_THUMBNAIL_PROPERTIES {
                dwFlags: DWM_TNP_VISIBLE | DWM_TNP_RECTDESTINATION | DWM_TNP_OPACITY,
                rcDestination: RECT {
                    left: 0,
                    top: 0,
                    right: (desk_rc.right - desk_rc.left).max(1),
                    bottom: (desk_rc.bottom - desk_rc.top).max(1),
                },
                opacity: 255,
                fVisible: true.into(),
                ..Default::default()
            };
            let created_147 = [2u32, 0u32, 1u32].into_iter().find_map(|flags| {
                api.create_single_thumbnail_visual(
                    hwnd,
                    desk_src,
                    flags,
                    &props,
                    ctx.desktop_device(),
                )
                .ok()
            });
            if let Some((desk_vis, d_thumb)) = created_147 {
                if let Ok(desk_fx) = EffectChain::new(ctx) {
                    // SAFETY: Adding `#147` desktop thumbnail visual directly to `container` above `wallpaper_wrapper`.
                    let add_ok = unsafe {
                        desk_vis
                            .SetEffect(&desk_fx.color)
                            .and_then(|()| container.AddVisual(&desk_vis, true, &wallpaper_wrapper))
                    };
                    if add_ok.is_ok() {
                        desktop_visual = Some(desk_vis);
                        desktop_thumb = d_thumb;
                        desktop_hwnd = Some(desk_src);
                        desktop_rect = Some(desk_rc);
                        desktop_effects = Some(desk_fx);
                    } else {
                        api.unregister_thumbnail(d_thumb);
                    }
                } else {
                    api.unregister_thumbnail(d_thumb);
                }
            }
        }

        // Top layer: `#163` live app windows directly inside `container` with its own `SetEffect`!
        let top_below = desktop_visual.as_ref().unwrap_or(&wallpaper_wrapper);
        // SAFETY: Attaching `#163` `shared_visual` directly to `container` and committing before `#164`.
        let attach_res = unsafe {
            shared_visual
                .SetEffect(&shared_effects.color)
                .and_then(|()| container.AddVisual(&shared_visual, true, top_below))
                .and_then(|()| ctx.desktop_device().Commit())
        };
        if let Err(err) = attach_res {
            // SAFETY: Cleaning up visuals if initial DComp attachment fails.
            unsafe {
                if let Some(dv) = &desktop_visual {
                    let _ = container.RemoveVisual(dv);
                }
                let _ = container.RemoveVisual(&wallpaper_wrapper);
            }
            if desktop_thumb != 0 {
                api.unregister_thumbnail(desktop_thumb);
            }
            api.unregister_thumbnail(thumb);
            return Err(err.into());
        }

        // SAFETY: Synchronizing DComp commit completion with DWM before `#164` updates.
        unsafe {
            let _ = ctx.desktop_device().WaitForCommitCompletion();
            let _ = DwmFlush();
        }

        self.api = Some(api);
        self.container = Some(container.clone());
        self.wallpaper_wrapper = Some(wallpaper_wrapper);
        self.wallpaper_visual = Some(wallpaper_visual);
        self.wallpaper_scale = Some(wallpaper_scale);
        self.wallpaper_effects = Some(wallpaper_effects);
        self.desktop_visual = desktop_visual;
        self.desktop_thumb = desktop_thumb;
        self.desktop_hwnd = desktop_hwnd;
        self.desktop_rect = desktop_rect;
        self.desktop_effects = desktop_effects;
        self.shared_visual = Some(shared_visual);
        self.thumb = thumb;
        self.shared_effects = Some(shared_effects);

        self.cached_vscreen = Some(vscreen);
        self.last_virtual_rect = None;
        self.last_excludes.clear();
        self.last_below_signature = 0;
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
    ) -> Result<(), GlassError> {
        let Some(api) = self.api else {
            return Ok(());
        };
        if self.shared_visual.is_none() {
            return Ok(());
        }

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

        if monitors_changed || self.wallpaper_rect != Some(virtual_rect) {
            let _ = self.bind_wallpaper(ctx, virtual_rect, monitors_changed);
        }

        if monitors_changed && self.desktop_thumb != 0 {
            if let Some(desk_src) = self.desktop_hwnd {
                let new_rc = query_window_rect_or_vscreen(desk_src, virtual_rect);
                if self.desktop_rect != Some(new_rc) {
                    self.desktop_rect = Some(new_rc);
                    let props = DWM_THUMBNAIL_PROPERTIES {
                        dwFlags: DWM_TNP_RECTDESTINATION,
                        rcDestination: RECT {
                            left: 0,
                            top: 0,
                            right: (new_rc.right - new_rc.left).max(1),
                            bottom: (new_rc.bottom - new_rc.top).max(1),
                        },
                        ..Default::default()
                    };
                    // SAFETY: Updating `#147` desktop thumbnail destination dimensions on monitor change.
                    unsafe {
                        let _ = DwmUpdateThumbnailProperties(self.desktop_thumb, &props);
                    }
                }
            }
        }

        self.update_all_layer_clips(vscreen)?;

        if refresh_z_order || self.last_virtual_rect != Some(virtual_rect) {
            // Anchor Z-order traversal at `target_hwnd` (CabinetWClass), never `backdrop_hwnd`,
            // so underlying apps are never accidentally added to `phwndsExclude`.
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
            let below_sig = compute_below_window_signature_excluding(z_anchor, hwnd);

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
            }
        }

        Ok(())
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
        if let Some(effects) = &mut self.wallpaper_effects {
            effects.apply(ctx, blur_radius, saturation, color_scale, luminosity_lift, animate_ms)?;
        }
        if let Some(effects) = &mut self.desktop_effects {
            effects.apply(ctx, blur_radius, saturation, color_scale, luminosity_lift, animate_ms)?;
        }
        if let Some(effects) = &mut self.shared_effects {
            effects.apply(ctx, blur_radius, saturation, color_scale, luminosity_lift, animate_ms)?;
        }
        if let Some(vscreen) = self.cached_vscreen {
            self.update_all_layer_clips(vscreen)?;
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

    fn has_desktop_icons_layer(&self) -> bool {
        self.desktop_visual.is_some()
    }

    fn detach(&mut self) {
        if let Some(container) = &self.container {
            // SAFETY: Removing direct sibling visuals from `container` and `wallpaper_visual` from `wallpaper_wrapper`.
            unsafe {
                if let Some(shared) = &self.shared_visual {
                    let _ = container.RemoveVisual(shared);
                }
                if let Some(desk) = &self.desktop_visual {
                    let _ = container.RemoveVisual(desk);
                }
                if let Some(wp_wrapper) = &self.wallpaper_wrapper {
                    if let Some(wp) = &self.wallpaper_visual {
                        let _ = wp_wrapper.RemoveVisual(wp);
                    }
                    let _ = container.RemoveVisual(wp_wrapper);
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
        self.desktop_hwnd = None;
        self.desktop_rect = None;
        self.target_hwnd = None;
        self.shared_visual = None;
        self.desktop_visual = None;
        self.wallpaper_wrapper = None;
        self.wallpaper_visual = None;
        self.wallpaper_scale = None;
        self.shared_effects = None;
        self.desktop_effects = None;
        self.wallpaper_effects = None;
        self.container = None;
        self.last_virtual_rect = None;
        self.last_excludes.clear();
        self.last_below_signature = 0;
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
    ) -> Result<(), GlassError> {
        Ok(())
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
    ) -> Result<(), GlassError> {
        let vscreen = query_virtual_screen();
        let monitors_changed = refresh_monitors || self.cached_vscreen != Some(vscreen);
        self.cached_vscreen = Some(vscreen);
        let virtual_rect = vscreen_to_rect(vscreen);
        self.last_client_origin = client_origin;
        self.last_client_size = client_size;

        if monitors_changed || self.wallpaper_rect != Some(virtual_rect) {
            let _ = self.bind_wallpaper(ctx, virtual_rect, monitors_changed);
        }
        self.update_clips(vscreen)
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
}
