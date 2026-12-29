use std::cell::RefCell;
use std::ffi::c_void;
use std::sync::Once;

use explorer_glass_core::{compute_caption_layout, effective_corner_radius_px, CaptionButton};
use windows::core::w;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, SelectObject, AC_SRC_ALPHA,
    AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION, DIB_RGB_COLORS, HBITMAP,
    HDC, HGDIOBJ,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetWindowRect, IsIconic, IsWindow,
    IsWindowVisible, IsZoomed, RegisterClassExW, SetWindowPos, ShowWindow, UpdateLayeredWindow,
    CS_HREDRAW, CS_VREDRAW, HTBOTTOM, HTBOTTOMLEFT, HTBOTTOMRIGHT, HTCAPTION, HTCLOSE, HTLEFT,
    HTMAXBUTTON, HTMINBUTTON, HTRIGHT, HTTOP, HTTOPLEFT, HTTOPRIGHT, HTTRANSPARENT, IDC_SIZENESW,
    IDC_SIZENS, IDC_SIZENWSE, IDC_SIZEWE, SWP_NOACTIVATE, SWP_NOSENDCHANGING, SWP_NOSIZE,
    SWP_NOZORDER, SW_HIDE, SW_SHOWNOACTIVATE, ULW_ALPHA, WM_ERASEBKGND, WM_NCHITTEST, WNDCLASSEXW,
    WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT, WS_POPUP,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CaptionRenderState {
    btn_w: i32,
    btn_h: i32,
    dpi: u32,
    hovered: CaptionButton,
    pressed: CaptionButton,
    is_maximized: bool,
    is_active: bool,
    is_dark: bool,
    corner_px_tenths: i32,
}

static CAPTION_CLASS_ONCE: Once = Once::new();

struct CaptionScratchSurface {
    width: i32,
    height: i32,
    dc: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u8,
}

const PERSISTENT_MAX_W: i32 = 256;
const PERSISTENT_MAX_H: i32 = 64;

impl CaptionScratchSurface {
    unsafe fn create(w: i32, h: i32) -> Option<Self> {
        let w = w.clamp(32, 1024);
        let h = h.clamp(16, 256);
        let dc = CreateCompatibleDC(HDC::default());
        if dc.is_invalid() {
            return None;
        }
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut ptr: *mut c_void = std::ptr::null_mut();
        let Ok(bmp) = CreateDIBSection(dc, &bmi, DIB_RGB_COLORS, &mut ptr, None, 0) else {
            let _ = DeleteDC(dc);
            return None;
        };
        if ptr.is_null() {
            let _ = DeleteObject(bmp);
            let _ = DeleteDC(dc);
            return None;
        }
        let old = SelectObject(dc, bmp);
        Some(Self {
            width: w,
            height: h,
            dc,
            bmp,
            old,
            bits: ptr as *mut u8,
        })
    }

    unsafe fn ensure_size(&mut self, w: i32, h: i32) -> bool {
        if w <= self.width && h <= self.height {
            return true;
        }
        let next_w = w.max(self.width).clamp(32, PERSISTENT_MAX_W);
        let next_h = h.max(self.height).clamp(16, PERSISTENT_MAX_H);
        if let Some(next) = Self::create(next_w, next_h) {
            *self = next;
            true
        } else {
            false
        }
    }
}

impl Drop for CaptionScratchSurface {
    fn drop(&mut self) {
        unsafe {
            if !self.dc.is_invalid() {
                if !self.old.is_invalid() {
                    SelectObject(self.dc, self.old);
                }
                if !self.bmp.is_invalid() {
                    let _ = DeleteObject(self.bmp);
                }
                let _ = DeleteDC(self.dc);
            }
        }
    }
}

thread_local! {
    static CAPTION_DIB: RefCell<Option<CaptionScratchSurface>> = const { RefCell::new(None) };
}

pub fn release_thread_scratch() {
    CAPTION_DIB.with(|cell| {
        if let Ok(mut b) = cell.try_borrow_mut() {
            *b = None;
        }
    });
}

#[inline]
fn blend_px(buf: &mut [u8], stride_px: usize, w: i32, h: i32, x: i32, y: i32, r: u8, g: u8, b: u8, a: u8) {
    if x < 0 || y < 0 || x >= w || y >= h || a == 0 {
        return;
    }
    let off = ((y as usize) * stride_px + (x as usize)) * 4;
    if off + 4 > buf.len() {
        return;
    }
    let sa = a as u32;
    let inv = 255 - sa;
    let sb = (b as u32 * sa + 127) / 255;
    let sg = (g as u32 * sa + 127) / 255;
    let sr = (r as u32 * sa + 127) / 255;

    buf[off] = (sb + (buf[off] as u32 * inv + 127) / 255).min(255) as u8;
    buf[off + 1] = (sg + (buf[off + 1] as u32 * inv + 127) / 255).min(255) as u8;
    buf[off + 2] = (sr + (buf[off + 2] as u32 * inv + 127) / 255).min(255) as u8;
    buf[off + 3] = (sa + (buf[off + 3] as u32 * inv + 127) / 255).min(255) as u8;
}

fn draw_line_aa(
    buf: &mut [u8],
    stride_px: usize,
    w: i32,
    h: i32,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    thickness: f32,
    r: u8,
    g: u8,
    b: u8,
    a: u8,
) {
    let min_x = (x0.min(x1) - thickness - 1.0).floor().max(0.0) as i32;
    let max_x = (x0.max(x1) + thickness + 1.0).ceil().min((w - 1) as f32) as i32;
    let min_y = (y0.min(y1) - thickness - 1.0).floor().max(0.0) as i32;
    let max_y = (y0.max(y1) + thickness + 1.0).ceil().min((h - 1) as f32) as i32;

    let dx = x1 - x0;
    let dy = y1 - y0;
    let len_sq = (dx * dx + dy * dy).max(1e-5);
    let half_t = thickness * 0.5;

    for y in min_y..=max_y {
        let py = (y as f32) + 0.5;
        for x in min_x..=max_x {
            let px = (x as f32) + 0.5;
            let t = (((px - x0) * dx + (py - y0) * dy) / len_sq).clamp(0.0, 1.0);
            let proj_x = x0 + t * dx;
            let proj_y = y0 + t * dy;
            let dist = ((px - proj_x).powi(2) + (py - proj_y).powi(2)).sqrt() - half_t;
            let cov = (0.5 - dist).clamp(0.0, 1.0);
            let pa = ((cov * (a as f32)).round() as u32).min(255) as u8;
            blend_px(buf, stride_px, w, h, x, y, r, g, b, pa);
        }
    }
}

fn fill_btn_rect_with_top_right_radius(
    buf: &mut [u8],
    stride_px: usize,
    w: i32,
    h: i32,
    x0: i32,
    x1: i32,
    r_px: f32,
    r: u8,
    g: u8,
    b: u8,
    a: u8,
) {
    let wf = w as f32;
    for y in 0..h {
        let py = (y as f32) + 0.5;
        for x in x0.max(0)..x1.min(w) {
            let px = (x as f32) + 0.5;
            let mut cov = 1.0f32;
            if r_px > 0.5 && px > wf - r_px && py < r_px {
                let cx = wf - r_px;
                let cy = r_px;
                let dist = ((px - cx).powi(2) + (py - cy).powi(2)).sqrt() - r_px;
                cov = (0.5 - dist).clamp(0.0, 1.0);
            }
            let pa = ((cov * (a as f32)).round() as u32).min(255) as u8;
            blend_px(buf, stride_px, w, h, x, y, r, g, b, pa);
        }
    }
}

fn render_caption_buttons_bgra(buf: &mut [u8], stride_px: usize, st: CaptionRenderState) {
    let bw = st.btn_w;
    let bh = st.btn_h;
    let w = bw * 3;
    let h = bh;
    let scale = (st.dpi.max(96) as f32) / 96.0;
    let r_px = if st.is_maximized {
        0.0
    } else {
        (st.corner_px_tenths as f32) / 10.0
    };

    for (idx, btn) in [
        (0, CaptionButton::Minimize),
        (1, CaptionButton::Maximize),
        (2, CaptionButton::Close),
    ] {
        let is_press = st.pressed == btn;
        let is_hov = st.hovered == btn;
        if !is_press && !is_hov {
            continue;
        }
        let (r, g, b, a) = if btn == CaptionButton::Close {
            if is_press {
                (184, 13, 28, 240)
            } else {
                (232, 17, 35, 230)
            }
        } else if st.is_dark {
            (255, 255, 255, if is_press { 44 } else { 28 })
        } else {
            (0, 0, 0, if is_press { 30 } else { 18 })
        };
        let x0 = idx * bw;
        let rad = if btn == CaptionButton::Close { r_px } else { 0.0 };
        fill_btn_rect_with_top_right_radius(buf, stride_px, w, h, x0, x0 + bw, rad, r, g, b, a);
    }

    let base_alpha: u8 = if st.is_active { 235 } else { 132 };
    let (gr, gg, gb) = if st.is_dark {
        (255u8, 255u8, 255u8)
    } else {
        (20u8, 24u8, 32u8)
    };
    let close_hot = st.hovered == CaptionButton::Close || st.pressed == CaptionButton::Close;
    let (cr, cg, cb, ca) = if close_hot {
        (255u8, 255u8, 255u8, 255u8)
    } else {
        (gr, gg, gb, base_alpha)
    };

    let stroke = (1.0 * scale).max(1.0);
    let cy = (bh as f32) * 0.5;
    let half = (4.5 * scale).round();

    // Minimize (_)
    let min_cx = (bw as f32) * 0.5;
    let min_y = cy.floor() + 0.5;
    draw_line_aa(
        buf, stride_px, w, h, min_cx - half, min_y, min_cx + half, min_y, stroke, gr, gg, gb,
        base_alpha,
    );

    // Maximize (□) or Restore (❐)
    let max_cx = (bw as f32) * 1.5;
    if !st.is_maximized {
        let l = (max_cx - half).floor() + 0.5;
        let r_x = (max_cx + half).floor() + 0.5;
        let t = (cy - half).floor() + 0.5;
        let b_y = (cy + half).floor() + 0.5;
        draw_line_aa(buf, stride_px, w, h, l, t, r_x, t, stroke, gr, gg, gb, base_alpha);
        draw_line_aa(buf, stride_px, w, h, r_x, t, r_x, b_y, stroke, gr, gg, gb, base_alpha);
        draw_line_aa(buf, stride_px, w, h, r_x, b_y, l, b_y, stroke, gr, gg, gb, base_alpha);
        draw_line_aa(buf, stride_px, w, h, l, b_y, l, t, stroke, gr, gg, gb, base_alpha);
    } else {
        let s = (3.8 * scale).round();
        let off = (2.0 * scale).round();
        let fl = (max_cx - s).floor() + 0.5;
        let fr = (max_cx + s - off).floor() + 0.5;
        let ft = (cy - s + off).floor() + 0.5;
        let fb = (cy + s).floor() + 0.5;
        draw_line_aa(buf, stride_px, w, h, fl, ft, fr, ft, stroke, gr, gg, gb, base_alpha);
        draw_line_aa(buf, stride_px, w, h, fr, ft, fr, fb, stroke, gr, gg, gb, base_alpha);
        draw_line_aa(buf, stride_px, w, h, fr, fb, fl, fb, stroke, gr, gg, gb, base_alpha);
        draw_line_aa(buf, stride_px, w, h, fl, fb, fl, ft, stroke, gr, gg, gb, base_alpha);

        let bl = fl + off;
        let bt = ft - off;
        let br = fr + off;
        let bb = fb - off;
        draw_line_aa(buf, stride_px, w, h, bl, bt, br, bt, stroke, gr, gg, gb, base_alpha);
        draw_line_aa(buf, stride_px, w, h, br, bt, br, bb, stroke, gr, gg, gb, base_alpha);
        draw_line_aa(buf, stride_px, w, h, bl, bt, bl, ft, stroke, gr, gg, gb, base_alpha);
        draw_line_aa(buf, stride_px, w, h, fr, bb, br, bb, stroke, gr, gg, gb, base_alpha);
    }

    // Close (×)
    let cls_cx = (bw as f32) * 2.5;
    let xh = (4.5 * scale).round();
    draw_line_aa(
        buf, stride_px, w, h, cls_cx - xh, cy - xh, cls_cx + xh, cy + xh, stroke, cr, cg, cb, ca,
    );
    draw_line_aa(
        buf, stride_px, w, h, cls_cx + xh, cy - xh, cls_cx - xh, cy + xh, stroke, cr, cg, cb, ca,
    );
}

unsafe extern "system" fn caption_overlay_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_NCHITTEST {
        return LRESULT(HTTRANSPARENT as isize);
    }
    if msg == WM_ERASEBKGND {
        return LRESULT(1);
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

fn ensure_caption_overlay_class() {
    CAPTION_CLASS_ONCE.call_once(|| unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(caption_overlay_wndproc),
            hInstance: hinst.into(),
            lpszClassName: w!("ExplorerGlassCaptionOverlay"),
            ..Default::default()
        };
        let _ = RegisterClassExW(&wc);
    });
}

pub struct CaptionOverlayChild {
    overlay_hwnd: HWND,
    last_pos: (i32, i32),
    last_state: Option<CaptionRenderState>,
    visible: bool,
}

impl Drop for CaptionOverlayChild {
    fn drop(&mut self) {
        unsafe {
            self.detach();
        }
    }
}

impl CaptionOverlayChild {
    pub unsafe fn attach(parent_hwnd: HWND) -> Option<Self> {
        let _dpi = explorer_glass_core::DpiContextGuard::enter_pm_v2();
        if parent_hwnd.0.is_null() || !IsWindow(parent_hwnd).as_bool() {
            return None;
        }
        ensure_caption_overlay_class();
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let overlay = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
            w!("ExplorerGlassCaptionOverlay"),
            w!(""),
            WS_POPUP,
            0,
            0,
            138,
            30,
            parent_hwnd,
            None,
            hinst,
            None,
        )
        .ok()?;
        Some(Self {
            overlay_hwnd: overlay,
            last_pos: (i32::MIN, i32::MIN),
            last_state: None,
            visible: false,
        })
    }

    pub unsafe fn detach(&mut self) {
        if !self.overlay_hwnd.0.is_null() {
            if IsWindow(self.overlay_hwnd).as_bool() {
                let _ = DestroyWindow(self.overlay_hwnd);
            }
            self.overlay_hwnd = HWND::default();
        }
        self.last_state = None;
        self.visible = false;
    }

    #[allow(clippy::too_many_arguments)]
    pub unsafe fn sync(
        &mut self,
        parent_hwnd: HWND,
        dpi: u32,
        hovered: CaptionButton,
        pressed: CaptionButton,
        is_maximized: bool,
        is_active: bool,
        is_dark: bool,
        corner_radius_dip: f32,
    ) {
        let _dpi = explorer_glass_core::DpiContextGuard::enter_pm_v2();
        if self.overlay_hwnd.0.is_null() || !IsWindow(self.overlay_hwnd).as_bool() {
            return;
        }
        let parent_visible = IsWindowVisible(parent_hwnd).as_bool() && !IsIconic(parent_hwnd).as_bool();
        if !parent_visible {
            if self.visible {
                let _ = ShowWindow(self.overlay_hwnd, SW_HIDE);
                self.visible = false;
            }
            return;
        }

        let mut frame_rc = RECT::default();
        if DwmGetWindowAttribute(
            parent_hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut frame_rc as *mut RECT as *mut _,
            std::mem::size_of::<RECT>() as u32,
        )
        .is_err()
            && GetWindowRect(parent_hwnd, &mut frame_rc).is_err()
        {
            return;
        }
        let fw = (frame_rc.right - frame_rc.left).max(1);
        let layout = compute_caption_layout(fw, dpi, is_maximized);
        let dst_x = frame_rc.left + layout.min_rc.left;
        let dst_y = frame_rc.top;
        let w = layout.btn_width * 3;
        let h = layout.caption_height;

        let r_px = effective_corner_radius_px(corner_radius_dip, dpi, is_maximized);
        let next_state = CaptionRenderState {
            btn_w: layout.btn_width,
            btn_h: layout.caption_height,
            dpi,
            hovered,
            pressed,
            is_maximized,
            is_active,
            is_dark,
            corner_px_tenths: (r_px * 10.0).round() as i32,
        };

        if self.last_state != Some(next_state) {
            let paint_overlay = |surf: &mut CaptionScratchSurface| {
                if w <= 0 || h <= 0 || w > surf.width || h > surf.height {
                    return;
                }
                let stride_px = surf.width as usize;
                let slice =
                    std::slice::from_raw_parts_mut(surf.bits, stride_px * (h as usize) * 4);
                slice.fill(0);
                render_caption_buttons_bgra(slice, stride_px, next_state);

                let pt_dst = POINT { x: dst_x, y: dst_y };
                let sz = SIZE { cx: w, cy: h };
                let pt_src = POINT { x: 0, y: 0 };
                let blend = BLENDFUNCTION {
                    BlendOp: AC_SRC_OVER as u8,
                    BlendFlags: 0,
                    SourceConstantAlpha: 255,
                    AlphaFormat: AC_SRC_ALPHA as u8,
                };
                let _ = UpdateLayeredWindow(
                    self.overlay_hwnd,
                    None,
                    Some(&pt_dst),
                    Some(&sz),
                    surf.dc,
                    Some(&pt_src),
                    COLORREF(0),
                    Some(&blend),
                    ULW_ALPHA,
                );
            };
            if w > PERSISTENT_MAX_W || h > PERSISTENT_MAX_H {
                if let Some(mut temp) = CaptionScratchSurface::create(w, h) {
                    paint_overlay(&mut temp);
                }
            } else {
                CAPTION_DIB.with(|cell| {
                    let mut borrow = cell.borrow_mut();
                    if borrow.is_none() {
                        *borrow = CaptionScratchSurface::create(
                            w.clamp(128, PERSISTENT_MAX_W),
                            h.clamp(32, PERSISTENT_MAX_H),
                        );
                    }
                    if let Some(surf) = borrow.as_mut() {
                        if surf.ensure_size(w, h) {
                            paint_overlay(surf);
                        }
                    }
                });
            }
            self.last_state = Some(next_state);
            self.last_pos = (dst_x, dst_y);
        } else if self.last_pos != (dst_x, dst_y) {
            let _ = SetWindowPos(
                self.overlay_hwnd,
                None,
                dst_x,
                dst_y,
                0,
                0,
                SWP_NOZORDER | SWP_NOACTIVATE | windows::Win32::UI::WindowsAndMessaging::SWP_NOSIZE,
            );
            self.last_pos = (dst_x, dst_y);
        }

        if !self.visible {
            let _ = ShowWindow(self.overlay_hwnd, SW_SHOWNOACTIVATE);
            self.visible = true;
        }
    }

    pub unsafe fn move_fast(
        &mut self,
        frame_left: i32,
        frame_top: i32,
        frame_width: i32,
        dpi: u32,
        is_maximized: bool,
    ) {
        let _dpi = explorer_glass_core::DpiContextGuard::enter_pm_v2();
        if self.overlay_hwnd.0.is_null() || !self.visible || !IsWindow(self.overlay_hwnd).as_bool() {
            return;
        }
        let layout = compute_caption_layout(frame_width.max(1), dpi, is_maximized);
        let dst_x = frame_left + layout.min_rc.left;
        let dst_y = frame_top;
        if self.last_pos != (dst_x, dst_y) {
            let _ = SetWindowPos(
                self.overlay_hwnd,
                None,
                dst_x,
                dst_y,
                0,
                0,
                SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOSIZE | SWP_NOSENDCHANGING,
            );
            self.last_pos = (dst_x, dst_y);
        }
    }
}

pub fn button_from_hit_test(ht: isize) -> CaptionButton {
    match ht as u32 {
        HTMINBUTTON => CaptionButton::Minimize,
        HTMAXBUTTON => CaptionButton::Maximize,
        HTCLOSE => CaptionButton::Close,
        _ => CaptionButton::None,
    }
}

pub fn is_resize_hit_test(ht: isize) -> bool {
    matches!(
        ht as u32,
        HTLEFT | HTRIGHT | HTTOP | HTBOTTOM | HTTOPLEFT | HTTOPRIGHT | HTBOTTOMLEFT | HTBOTTOMRIGHT
    )
}

pub fn cursor_for_resize_hit_test(ht: isize) -> Option<windows::core::PCWSTR> {
    match ht as u32 {
        HTLEFT | HTRIGHT => Some(IDC_SIZEWE),
        HTTOP | HTBOTTOM => Some(IDC_SIZENS),
        HTTOPLEFT | HTBOTTOMRIGHT => Some(IDC_SIZENWSE),
        HTTOPRIGHT | HTBOTTOMLEFT => Some(IDC_SIZENESW),
        _ => None,
    }
}

pub fn compute_resized_rect(
    start_rc: RECT,
    start_pt: POINT,
    cur_pt: POINT,
    ht: u32,
    min_w: i32,
    min_h: i32,
) -> RECT {
    let dx = cur_pt.x - start_pt.x;
    let dy = cur_pt.y - start_pt.y;
    let mut rc = start_rc;

    if matches!(ht, HTLEFT | HTTOPLEFT | HTBOTTOMLEFT) {
        rc.left = (start_rc.left + dx).min(start_rc.right - min_w);
    }
    if matches!(ht, HTRIGHT | HTTOPRIGHT | HTBOTTOMRIGHT) {
        rc.right = (start_rc.right + dx).max(start_rc.left + min_w);
    }
    if matches!(ht, HTTOP | HTTOPLEFT | HTTOPRIGHT) {
        rc.top = (start_rc.top + dy).min(start_rc.bottom - min_h);
    }
    if matches!(ht, HTBOTTOM | HTBOTTOMLEFT | HTBOTTOMRIGHT) {
        rc.bottom = (start_rc.bottom + dy).max(start_rc.top + min_h);
    }
    rc
}

fn pt_in_rect(rc: RECT, x: i32, y: i32) -> bool {
    x >= rc.left && x < rc.right && y >= rc.top && y < rc.bottom
}

pub fn hit_test_borderless_rect(
    frame_rc: RECT,
    screen_pt: POINT,
    dpi: u32,
    is_maximized: bool,
) -> Option<isize> {
    let fw = frame_rc.right - frame_rc.left;
    let fh = frame_rc.bottom - frame_rc.top;
    if fw <= 0 || fh <= 0 {
        return None;
    }

    let rx = screen_pt.x - frame_rc.left;
    let ry = screen_pt.y - frame_rc.top;
    if rx < 0 || ry < 0 || rx >= fw || ry >= fh {
        return None;
    }

    let scale = (dpi.max(96) as f32) / 96.0;
    let edge = (6.0 * scale).round() as i32;
    let top_edge = (5.0 * scale).round() as i32;
    let corner = (14.0 * scale).round() as i32;

    if !is_maximized {
        if ry < top_edge {
            if rx < corner {
                return Some(HTTOPLEFT as isize);
            }
            if rx >= fw - corner {
                return Some(HTTOPRIGHT as isize);
            }
            return Some(HTTOP as isize);
        }
        if rx < edge && ry < corner {
            return Some(HTTOPLEFT as isize);
        }
        if rx >= fw - edge && ry < corner {
            return Some(HTTOPRIGHT as isize);
        }
        if ry >= fh - edge {
            if rx < corner {
                return Some(HTBOTTOMLEFT as isize);
            }
            if rx >= fw - corner {
                return Some(HTBOTTOMRIGHT as isize);
            }
            return Some(HTBOTTOM as isize);
        }
        if rx < edge {
            return Some(HTLEFT as isize);
        }
        if rx >= fw - edge {
            return Some(HTRIGHT as isize);
        }
    }

    let layout = compute_caption_layout(fw, dpi, is_maximized);
    if pt_in_rect(layout.close_rc, rx, ry) {
        return Some(HTCLOSE as isize);
    }
    if pt_in_rect(layout.max_rc, rx, ry) {
        return Some(HTMAXBUTTON as isize);
    }
    if pt_in_rect(layout.min_rc, rx, ry) {
        return Some(HTMINBUTTON as isize);
    }
    if ry < layout.caption_height {
        return Some(HTCAPTION as isize);
    }

    None
}

pub unsafe fn hit_test_borderless_window(hwnd: HWND, screen_pt: POINT, dpi: u32) -> Option<isize> {
    let mut frame_rc = RECT::default();
    if DwmGetWindowAttribute(
        hwnd,
        DWMWA_EXTENDED_FRAME_BOUNDS,
        &mut frame_rc as *mut RECT as *mut _,
        std::mem::size_of::<RECT>() as u32,
    )
    .is_err()
        && GetWindowRect(hwnd, &mut frame_rc).is_err()
    {
        return None;
    }
    let is_max = IsZoomed(hwnd).as_bool();
    hit_test_borderless_rect(frame_rc, screen_pt, dpi, is_max)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_borderless_hit_test_caption_and_edges() {
        let frame = RECT {
            left: 100,
            top: 100,
            right: 1100,
            bottom: 800,
        };
        assert_eq!(
            hit_test_borderless_rect(frame, POINT { x: 1080, y: 115 }, 96, false),
            Some(HTCLOSE as isize)
        );
        assert_eq!(
            hit_test_borderless_rect(frame, POINT { x: 1030, y: 115 }, 96, false),
            Some(HTMAXBUTTON as isize)
        );
        assert_eq!(
            hit_test_borderless_rect(frame, POINT { x: 980, y: 115 }, 96, false),
            Some(HTMINBUTTON as isize)
        );
        assert_eq!(
            hit_test_borderless_rect(frame, POINT { x: 102, y: 400 }, 96, false),
            Some(HTLEFT as isize)
        );
        assert_eq!(
            hit_test_borderless_rect(frame, POINT { x: 1098, y: 798 }, 96, false),
            Some(HTBOTTOMRIGHT as isize)
        );
        // When maximized, edge hit-test is disabled and top-right goes straight to Close
        assert_eq!(
            hit_test_borderless_rect(frame, POINT { x: 1099, y: 101 }, 96, true),
            Some(HTCLOSE as isize)
        );
        assert_eq!(
            hit_test_borderless_rect(frame, POINT { x: 160, y: 104 }, 96, false),
            Some(HTTOP as isize)
        );
        assert_eq!(
            hit_test_borderless_rect(frame, POINT { x: 160, y: 106 }, 96, false),
            Some(HTCAPTION as isize)
        );
        assert_eq!(
            hit_test_borderless_rect(frame, POINT { x: 160, y: 115 }, 96, false),
            Some(HTCAPTION as isize)
        );
        assert_eq!(
            hit_test_borderless_rect(frame, POINT { x: 160, y: 145 }, 96, false),
            None
        );
    }

    #[test]
    fn test_cursor_for_resize_hit_test() {
        for ht in [
            HTLEFT,
            HTRIGHT,
            HTTOP,
            HTBOTTOM,
            HTTOPLEFT,
            HTTOPRIGHT,
            HTBOTTOMLEFT,
            HTBOTTOMRIGHT,
        ] {
            assert!(cursor_for_resize_hit_test(ht as isize).is_some());
        }
        assert!(cursor_for_resize_hit_test(HTCAPTION as isize).is_none());
        assert!(cursor_for_resize_hit_test(HTCLOSE as isize).is_none());
    }

    #[test]
    fn test_compute_resized_rect_clamps_minimums() {
        let start = RECT {
            left: 100,
            top: 100,
            right: 700,
            bottom: 600,
        };
        let next = compute_resized_rect(
            start,
            POINT { x: 700, y: 600 },
            POINT { x: 200, y: 200 },
            HTBOTTOMRIGHT,
            480,
            340,
        );
        assert_eq!(next.right - next.left, 480);
        assert_eq!(next.bottom - next.top, 340);
    }
}
