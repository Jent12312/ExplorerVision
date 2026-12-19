use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Direct2D::Common::{D2D1_COLOR_F, D2D_POINT_2F, D2D_RECT_F};
use windows::Win32::Graphics::Direct2D::{
    ID2D1Factory, ID2D1RoundedRectangleGeometry, ID2D1SolidColorBrush, D2D1_ANTIALIAS_MODE_ALIASED,
    D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_LAYER_PARAMETERS1, D2D1_ROUNDED_RECT,
};
use windows::Win32::Graphics::DirectComposition::{
    IDCompositionSurface, IDCompositionTarget, IDCompositionVisual2,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM,
};
use windows::Win32::UI::WindowsAndMessaging::IsWindow;

use crate::graphics::{GlassError, GlassGraphicsContext};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CaptionButton {
    #[default]
    None,
    Minimize,
    Maximize,
    Close,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CaptionLayout {
    pub caption_height: i32,
    pub btn_width: i32,
    pub min_rc: RECT,
    pub max_rc: RECT,
    pub close_rc: RECT,
}

pub fn compute_caption_layout(frame_width: i32, dpi: u32, is_maximized: bool) -> CaptionLayout {
    let fw = frame_width.max(1);
    let scale = (dpi.max(96) as f32) / 96.0;
    let btn_w = (46.0 * scale).round() as i32;
    let btn_h = ((if is_maximized { 28.0 } else { 30.0 }) * scale).round() as i32;

    let close_left = (fw - btn_w).max(0);
    let max_left = (close_left - btn_w).max(0);
    let min_left = (max_left - btn_w).max(0);

    CaptionLayout {
        caption_height: btn_h,
        btn_width: btn_w,
        min_rc: RECT {
            left: min_left,
            top: 0,
            right: max_left,
            bottom: btn_h,
        },
        max_rc: RECT {
            left: max_left,
            top: 0,
            right: close_left,
            bottom: btn_h,
        },
        close_rc: RECT {
            left: close_left,
            top: 0,
            right: fw,
            bottom: btn_h,
        },
    }
}

type CaptionRenderKey = (u32, u32, u8, u8, bool, bool, bool, i32);

pub struct CaptionButtonsOverlay {
    target: IDCompositionTarget,
    root_visual: IDCompositionVisual2,
    buttons_visual: IDCompositionVisual2,
    surface: Option<IDCompositionSurface>,
    surface_size: (u32, u32),
    last_render_key: Option<CaptionRenderKey>,
}

impl Drop for CaptionButtonsOverlay {
    fn drop(&mut self) {
        // SAFETY: Clearing topmost DComp target root on drop.
        unsafe {
            let _ = self.root_visual.RemoveAllVisuals();
            let _ = self.target.SetRoot(None);
        }
    }
}

impl CaptionButtonsOverlay {
    pub fn attach(ctx: &GlassGraphicsContext, target_hwnd: HWND) -> Result<Self, GlassError> {
        // SAFETY: Validating `target_hwnd` before creating topmost DComp target.
        if target_hwnd.0.is_null() || !unsafe { IsWindow(target_hwnd).as_bool() } {
            return Err(GlassError::InvalidWindow);
        }
        let dev = ctx.desktop_device();
        // SAFETY: Creating a topmost (`topmost = true`) DComp target on `target_hwnd` so caption buttons
        // render cleanly above child Ribbon/DirectUI HWNDs while remaining click-through.
        let (target, root_visual, buttons_visual) = unsafe {
            let target = dev.CreateTargetForHwnd(target_hwnd, true)?;
            let root: IDCompositionVisual2 = dev.CreateVisual()?;
            let btns: IDCompositionVisual2 = dev.CreateVisual()?;
            root.AddVisual(&btns, false, None)?;
            target.SetRoot(&root)?;
            (target, root, btns)
        };

        Ok(Self {
            target,
            root_visual,
            buttons_visual,
            surface: None,
            surface_size: (0, 0),
            last_render_key: None,
        })
    }

    pub fn detach(&mut self, ctx: &GlassGraphicsContext) {
        // SAFETY: Detaching topmost DComp visual tree from target window and committing.
        unsafe {
            let _ = self.root_visual.RemoveAllVisuals();
            let _ = self.target.SetRoot(None);
        }
        self.surface = None;
        self.surface_size = (0, 0);
        self.last_render_key = None;
        let _ = ctx.commit();
    }

    #[allow(clippy::too_many_arguments)]
    pub fn update(
        &mut self,
        ctx: &GlassGraphicsContext,
        frame_width: i32,
        offset_x_inset: i32,
        offset_y_inset: i32,
        dpi: u32,
        hovered: CaptionButton,
        pressed: CaptionButton,
        is_maximized: bool,
        is_active: bool,
        is_dark: bool,
        corner_radius_px: f32,
    ) -> Result<(), GlassError> {
        let layout = compute_caption_layout(frame_width, dpi, is_maximized);
        let btn_w = layout.btn_width.max(1) as u32;
        let btn_h = layout.caption_height.max(1) as u32;
        let surf_w = btn_w * 3;
        let surf_h = btn_h;

        let ox = (offset_x_inset + layout.min_rc.left) as f32;
        let oy = offset_y_inset as f32;
        // SAFETY: Positioning caption buttons visual at top-right of visible window frame.
        unsafe {
            self.buttons_visual.SetOffsetX2(ox)?;
            self.buttons_visual.SetOffsetY2(oy)?;
        }

        if self.surface.is_none() || self.surface_size != (surf_w, surf_h) {
            // SAFETY: Creating DComp surface sized to the 3 caption buttons.
            let surf = unsafe {
                ctx.desktop_device().CreateSurface(
                    surf_w,
                    surf_h,
                    DXGI_FORMAT_B8G8R8A8_UNORM,
                    DXGI_ALPHA_MODE_PREMULTIPLIED,
                )?
            };
            // SAFETY: Binding surface to `buttons_visual`.
            unsafe {
                self.buttons_visual.SetContent(&surf)?;
            }
            self.surface = Some(surf);
            self.surface_size = (surf_w, surf_h);
            self.last_render_key = None;
        }

        let btn_id = |b: CaptionButton| -> u8 {
            match b {
                CaptionButton::None => 0,
                CaptionButton::Minimize => 1,
                CaptionButton::Maximize => 2,
                CaptionButton::Close => 3,
            }
        };
        let r_tenths = (corner_radius_px * 10.0).round() as i32;
        let key = (
            surf_w,
            surf_h,
            btn_id(hovered),
            btn_id(pressed),
            is_maximized,
            is_active,
            is_dark,
            r_tenths,
        );
        if self.last_render_key == Some(key) {
            return ctx.commit();
        }

        let Some(surf) = &self.surface else {
            return Ok(());
        };
        let scale = (dpi.max(96) as f32) / 96.0;
        let bw = btn_w as f32;
        let bh = btn_h as f32;

        ctx.draw_surface(surf, |dc| {
            // SAFETY: Drawing vector Win10 caption buttons inside active D2D1 BeginDraw/EndDraw.
            unsafe {
                dc.Clear(Some(&D2D1_COLOR_F {
                    r: 0.0,
                    g: 0.0,
                    b: 0.0,
                    a: 0.0,
                }));

                let mut pushed_clip = false;
                if corner_radius_px > 0.5 && !is_maximized {
                    let factory: ID2D1Factory = dc.GetFactory()?;
                    // Extend left/bottom by corner_radius so only top-right corner is rounded.
                    let r = corner_radius_px;
                    let geom: ID2D1RoundedRectangleGeometry = factory.CreateRoundedRectangleGeometry(
                        &D2D1_ROUNDED_RECT {
                            rect: D2D_RECT_F {
                                left: -r,
                                top: 0.0,
                                right: bw * 3.0,
                                bottom: bh + r,
                            },
                            radiusX: r,
                            radiusY: r,
                        },
                    )?;
                    let layer_params = D2D1_LAYER_PARAMETERS1 {
                        contentBounds: D2D_RECT_F {
                            left: 0.0,
                            top: 0.0,
                            right: bw * 3.0,
                            bottom: bh,
                        },
                        geometricMask: std::mem::ManuallyDrop::new(Some(geom.into())),
                        maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                        maskTransform: windows::Foundation::Numerics::Matrix3x2::identity(),
                        opacity: 1.0,
                        opacityBrush: std::mem::ManuallyDrop::new(None),
                        layerOptions: Default::default(),
                    };
                    dc.PushLayer(&layer_params, None);
                    // Drop the ManuallyDrop-wrapped COM reference cleanly via take().
                    let mut p = layer_params;
                    std::mem::ManuallyDrop::drop(&mut p.geometricMask);
                    pushed_clip = true;
                }

                let draw_btn_bg = |idx: usize, btn: CaptionButton| -> windows::core::Result<()> {
                    let is_press = pressed == btn;
                    let is_hov = hovered == btn;
                    if !is_press && !is_hov {
                        return Ok(());
                    }
                    let color = if btn == CaptionButton::Close {
                        if is_press {
                            D2D1_COLOR_F {
                                r: 0.72,
                                g: 0.05,
                                b: 0.11,
                                a: 0.94,
                            }
                        } else {
                            D2D1_COLOR_F {
                                r: 0.91,
                                g: 0.07,
                                b: 0.14,
                                a: 0.90,
                            }
                        }
                    } else if is_dark {
                        D2D1_COLOR_F {
                            r: 1.0,
                            g: 1.0,
                            b: 1.0,
                            a: if is_press { 0.17 } else { 0.11 },
                        }
                    } else {
                        D2D1_COLOR_F {
                            r: 0.0,
                            g: 0.0,
                            b: 0.0,
                            a: if is_press { 0.12 } else { 0.07 },
                        }
                    };
                    let brush: ID2D1SolidColorBrush = dc.CreateSolidColorBrush(&color, None)?;
                    let x0 = (idx as f32) * bw;
                    dc.FillRectangle(
                        &D2D_RECT_F {
                            left: x0,
                            top: 0.0,
                            right: x0 + bw,
                            bottom: bh,
                        },
                        &brush,
                    );
                    Ok(())
                };

                draw_btn_bg(0, CaptionButton::Minimize)?;
                draw_btn_bg(1, CaptionButton::Maximize)?;
                draw_btn_bg(2, CaptionButton::Close)?;

                let base_glyph = if is_dark {
                    D2D1_COLOR_F {
                        r: 1.0,
                        g: 1.0,
                        b: 1.0,
                        a: if is_active { 0.92 } else { 0.52 },
                    }
                } else {
                    D2D1_COLOR_F {
                        r: 0.08,
                        g: 0.09,
                        b: 0.12,
                        a: if is_active { 0.90 } else { 0.48 },
                    }
                };
                let close_glyph = if hovered == CaptionButton::Close || pressed == CaptionButton::Close {
                    D2D1_COLOR_F {
                        r: 1.0,
                        g: 1.0,
                        b: 1.0,
                        a: 1.0,
                    }
                } else {
                    base_glyph
                };

                let base_brush: ID2D1SolidColorBrush = dc.CreateSolidColorBrush(&base_glyph, None)?;
                let close_brush: ID2D1SolidColorBrush = dc.CreateSolidColorBrush(&close_glyph, None)?;
                let stroke = (1.0 * scale).max(1.0);
                let half_icon = (5.0 * scale).round();

                // Minimize (_) - crisp aliased horizontal line
                dc.SetAntialiasMode(D2D1_ANTIALIAS_MODE_ALIASED);
                let min_cx = (bw * 0.5).floor();
                let cy = (bh * 0.5).floor() + 0.5;
                dc.DrawLine(
                    D2D_POINT_2F { x: min_cx - half_icon, y: cy },
                    D2D_POINT_2F { x: min_cx + half_icon, y: cy },
                    &base_brush,
                    stroke,
                    None,
                );

                // Maximize (□) or Restore (❐)
                let max_cx = (bw * 1.5).floor() + 0.5;
                let max_cy = (bh * 0.5).floor() + 0.5;
                if !is_maximized {
                    let h = half_icon - 0.5;
                    dc.DrawRectangle(
                        &D2D_RECT_F {
                            left: max_cx - h,
                            top: max_cy - h,
                            right: max_cx + h,
                            bottom: max_cy + h,
                        },
                        &base_brush,
                        stroke,
                        None,
                    );
                } else {
                    let h = (4.0 * scale).round();
                    let off = (2.0 * scale).round();
                    dc.DrawRectangle(
                        &D2D_RECT_F {
                            left: max_cx - h - 0.5,
                            top: max_cy - h + off - 0.5,
                            right: max_cx + h - off + 0.5,
                            bottom: max_cy + h + 0.5,
                        },
                        &base_brush,
                        stroke,
                        None,
                    );
                    let bx0 = max_cx - h + off - 0.5;
                    let by0 = max_cy - h - 0.5;
                    let bx1 = max_cx + h + 0.5;
                    let by1 = max_cy + h - off + 0.5;
                    dc.DrawLine(
                        D2D_POINT_2F { x: bx0, y: by0 },
                        D2D_POINT_2F { x: bx1, y: by0 },
                        &base_brush,
                        stroke,
                        None,
                    );
                    dc.DrawLine(
                        D2D_POINT_2F { x: bx1, y: by0 },
                        D2D_POINT_2F { x: bx1, y: by1 },
                        &base_brush,
                        stroke,
                        None,
                    );
                }

                // Close (×) - per-primitive anti-aliased diagonal cross
                dc.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
                let cls_cx = (bw * 2.5).floor() + 0.5;
                let cls_cy = (bh * 0.5).floor() + 0.5;
                let xh = (4.5 * scale).round();
                dc.DrawLine(
                    D2D_POINT_2F { x: cls_cx - xh, y: cls_cy - xh },
                    D2D_POINT_2F { x: cls_cx + xh, y: cls_cy + xh },
                    &close_brush,
                    stroke,
                    None,
                );
                dc.DrawLine(
                    D2D_POINT_2F { x: cls_cx + xh, y: cls_cy - xh },
                    D2D_POINT_2F { x: cls_cx - xh, y: cls_cy + xh },
                    &close_brush,
                    stroke,
                    None,
                );

                if pushed_clip {
                    dc.PopLayer();
                }
            }
            Ok(())
        })?;

        self.last_render_key = Some(key);
        ctx.commit()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_caption_layout_dpi_scaling_and_button_rects() {
        let l1 = compute_caption_layout(1000, 96, false);
        assert_eq!(l1.btn_width, 46);
        assert_eq!(l1.caption_height, 30);
        assert_eq!(l1.close_rc.left, 954);
        assert_eq!(l1.close_rc.right, 1000);
        assert_eq!(l1.max_rc.left, 908);
        assert_eq!(l1.max_rc.right, 954);
        assert_eq!(l1.min_rc.left, 862);
        assert_eq!(l1.min_rc.right, 908);

        let l2 = compute_caption_layout(1000, 144, true);
        assert_eq!(l2.btn_width, 69);
        assert_eq!(l2.caption_height, 42);
    }
}
