use std::cell::RefCell;
use std::ffi::c_void;

use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GdiAlphaBlend,
    GetWindowDC, PatBlt, ReleaseDC, SelectObject, AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, BLACKNESS, BLENDFUNCTION, DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ,
    SRCCOPY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetScrollBarInfo, GetWindowRect, OBJID_HSCROLL, OBJID_VSCROLL, SCROLLBARINFO,
};

struct ScrollbarScratchSurface {
    width: i32,
    height: i32,
    dc: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u8,
}

#[inline]
fn fits_persistent_scrollbar(w: i32, h: i32) -> bool {
    (w <= 64 && h <= 1024) || (w <= 1024 && h <= 64)
}

impl ScrollbarScratchSurface {
    unsafe fn create(w: i32, h: i32) -> Option<Self> {
        let w = w.clamp(16, 2048);
        let h = h.clamp(16, 2048);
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
        let grown_w = w.max(self.width);
        let grown_h = h.max(self.height);
        let (next_w, next_h) = if fits_persistent_scrollbar(grown_w, grown_h) {
            (grown_w, grown_h)
        } else {
            (w, h)
        };
        if let Some(next) = Self::create(next_w, next_h) {
            *self = next;
            true
        } else {
            false
        }
    }
}

impl Drop for ScrollbarScratchSurface {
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
    static SCROLLBAR_SURFACE: RefCell<Option<ScrollbarScratchSurface>> = const { RefCell::new(None) };
}

pub fn release_thread_scratch() {
    SCROLLBAR_SURFACE.with(|cell| {
        if let Ok(mut b) = cell.try_borrow_mut() {
            *b = None;
        }
    });
}

unsafe fn with_scrollbar_surface(w: i32, h: i32, f: impl FnOnce(&mut ScrollbarScratchSurface)) {
    if !fits_persistent_scrollbar(w, h) {
        if let Some(mut temp) = ScrollbarScratchSurface::create(w, h) {
            f(&mut temp);
        }
        return;
    }
    SCROLLBAR_SURFACE.with(|cell| {
        let mut borrow = cell.borrow_mut();
        if borrow.is_none() {
            *borrow = ScrollbarScratchSurface::create(w.max(32), h.max(32));
        }
        let Some(surf) = borrow.as_mut() else {
            return;
        };
        if !surf.ensure_size(w, h) {
            return;
        }
        f(surf);
    });
}

pub fn scrollbar_thumb_color(state_id: i32, is_dark: bool) -> (u8, u8, u8, u8) {
    // SCRBS_NORMAL=1, SCRBS_HOT=2, SCRBS_PRESSED=3, SCRBS_DISABLED=4, SCRBS_HOVER=5
    let alpha = match state_id {
        3 => {
            if is_dark {
                158
            } else {
                153
            }
        }
        2 | 5 => {
            if is_dark {
                122
            } else {
                118
            }
        }
        4 => {
            if is_dark {
                38
            } else {
                34
            }
        }
        _ => {
            if is_dark {
                72
            } else {
                66
            }
        }
    };
    if is_dark {
        (255, 255, 255, alpha)
    } else {
        (24, 28, 36, alpha)
    }
}

pub fn compute_capsule_thumb_rect(
    rect: RECT,
    vertical: bool,
    hot_or_pressed: bool,
    dpi: u32,
) -> RECT {
    let scale = (dpi.max(96) as f32) / 96.0;
    let thickness = ((if hot_or_pressed { 8.0 } else { 5.0 }) * scale).round() as i32;
    let end_pad = (2.0 * scale).round() as i32;

    if vertical {
        let track_w = (rect.right - rect.left).max(1);
        let t = thickness.min(track_w).max(2);
        let left = rect.left + (track_w - t) / 2;
        let top = (rect.top + end_pad).min(rect.bottom - 2);
        let bottom = (rect.bottom - end_pad).max(top + 2);
        RECT {
            left,
            top,
            right: left + t,
            bottom,
        }
    } else {
        let track_h = (rect.bottom - rect.top).max(1);
        let t = thickness.min(track_h).max(2);
        let top = rect.top + (track_h - t) / 2;
        let left = (rect.left + end_pad).min(rect.right - 2);
        let right = (rect.right - end_pad).max(left + 2);
        RECT {
            left,
            top,
            right,
            bottom: top + t,
        }
    }
}

/// Rasterizes a smooth anti-aliased stadium/capsule in premultiplied BGRA.
pub fn rasterize_capsule_premul_bgra(
    buf: &mut [u8],
    stride_px: usize,
    w: i32,
    h: i32,
    r: u8,
    g: u8,
    b: u8,
    max_alpha: u8,
) {
    if w <= 0 || h <= 0 {
        return;
    }
    let wf = w as f32;
    let hf = h as f32;
    let radius = (wf.min(hf) * 0.5).max(0.5);
    let cx = wf * 0.5;
    let cy = hf * 0.5;
    let half_bx = (cx - radius).max(0.0);
    let half_by = (cy - radius).max(0.0);

    for y in 0..h {
        let py = (y as f32) + 0.5;
        let dy = (py - cy).abs() - half_by;
        let row_off = (y as usize) * stride_px * 4;
        for x in 0..w {
            let px = (x as f32) + 0.5;
            let dx = (px - cx).abs() - half_bx;
            let qx = dx.max(0.0);
            let qy = dy.max(0.0);
            let dist = (qx * qx + qy * qy).sqrt() + dx.max(dy).min(0.0) - radius;
            let cov = (0.5 - dist).clamp(0.0, 1.0);
            let a = ((cov * (max_alpha as f32)).round() as u32).min(255);
            let off = row_off + (x as usize) * 4;
            if off + 4 <= buf.len() {
                if a == 0 {
                    buf[off..off + 4].copy_from_slice(&[0, 0, 0, 0]);
                } else {
                    buf[off] = ((b as u32 * a + 127) / 255) as u8;
                    buf[off + 1] = ((g as u32 * a + 127) / 255) as u8;
                    buf[off + 2] = ((r as u32 * a + 127) / 255) as u8;
                    buf[off + 3] = a as u8;
                }
            }
        }
    }
}

unsafe fn erase_area_black(hdc: HDC, rect: RECT, clip: Option<RECT>) {
    let mut rc = rect;
    if let Some(c) = clip {
        rc.left = rc.left.max(c.left);
        rc.top = rc.top.max(c.top);
        rc.right = rc.right.min(c.right);
        rc.bottom = rc.bottom.min(c.bottom);
    }
    let w = rc.right - rc.left;
    let h = rc.bottom - rc.top;
    if w > 0 && h > 0 {
        let _ = PatBlt(hdc, rc.left, rc.top, w, h, BLACKNESS);
    }
}

unsafe fn draw_subtle_chevron(hdc: HDC, rect: RECT, state_id: i32, is_dark: bool) {
    // Only draw subtle chevron when hovered or pressed; remain invisible at rest.
    let mod4 = ((state_id - 1).max(0)) % 4;
    if mod4 != 1 && mod4 != 2 {
        return;
    }
    let dir = (state_id - 1) / 4; // 0=up, 1=down, 2=left, 3=right
    let w = rect.right - rect.left;
    let h = rect.bottom - rect.top;
    if w < 8 || h < 8 || w > 64 || h > 64 {
        return;
    }
    let alpha = if mod4 == 2 { 150u8 } else { 110u8 };
    let (r, g, b) = if is_dark {
        (255u8, 255u8, 255u8)
    } else {
        (20u8, 24u8, 32u8)
    };
    with_scrollbar_surface(w, h, |surf| {
        let stride_px = surf.width as usize;
        let slice = std::slice::from_raw_parts_mut(surf.bits, stride_px * (h as usize) * 4);
        slice.fill(0);

        let cx = w / 2;
        let cy = h / 2;
        let px = [
            ((b as u32 * alpha as u32 + 127) / 255) as u8,
            ((g as u32 * alpha as u32 + 127) / 255) as u8,
            ((r as u32 * alpha as u32 + 127) / 255) as u8,
            alpha,
        ];
        let mut put = |x: i32, y: i32| {
            if x >= 0 && x < w && y >= 0 && y < h {
                let off = ((y as usize) * stride_px + (x as usize)) * 4;
                slice[off..off + 4].copy_from_slice(&px);
            }
        };
        for i in 0..=3 {
            match dir {
                0 => {
                    put(cx - i, cy - 1 + i);
                    put(cx + i, cy - 1 + i);
                }
                1 => {
                    put(cx - i, cy + 1 - i);
                    put(cx + i, cy + 1 - i);
                }
                2 => {
                    put(cx - 1 + i, cy - i);
                    put(cx - 1 + i, cy + i);
                }
                _ => {
                    put(cx + 1 - i, cy - i);
                    put(cx + 1 - i, cy + i);
                }
            }
        }

        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let _ = GdiAlphaBlend(hdc, rect.left, rect.top, w, h, surf.dc, 0, 0, w, h, blend);
    });
}

pub unsafe fn draw_glass_scrollbar_part(
    hdc: HDC,
    part_id: i32,
    state_id: i32,
    rect: RECT,
    clip: Option<RECT>,
    dpi: u32,
    is_dark: bool,
) -> bool {
    if hdc.is_invalid() {
        return false;
    }
    match part_id {
        // Tracks (4..=7) and SizeBox (10) -> clear to transparent
        4..=7 | 10 => {
            erase_area_black(hdc, rect, clip);
            true
        }
        // Grippers (8..=9) -> suppress opaque gripper lines
        8 | 9 => true,
        // Arrow buttons (1) -> clear to transparent; subtle chevron on hover/press only
        1 => {
            erase_area_black(hdc, rect, clip);
            draw_subtle_chevron(hdc, rect, state_id, is_dark);
            true
        }
        // Thumbs (2=horz, 3=vert)
        2 | 3 => {
            erase_area_black(hdc, rect, clip);
            let vertical = part_id == 3;
            let hot_or_pressed = matches!(state_id, 2 | 3 | 5);
            let thumb_rc = compute_capsule_thumb_rect(rect, vertical, hot_or_pressed, dpi);
            let w = thumb_rc.right - thumb_rc.left;
            let h = thumb_rc.bottom - thumb_rc.top;
            if w <= 0 || h <= 0 || w > 2048 || h > 2048 {
                return true;
            }
            let (r, g, b, max_a) = scrollbar_thumb_color(state_id, is_dark);
            with_scrollbar_surface(w, h, |surf| {
                let stride_px = surf.width as usize;
                let slice =
                    std::slice::from_raw_parts_mut(surf.bits, stride_px * (h as usize) * 4);
                rasterize_capsule_premul_bgra(slice, stride_px, w, h, r, g, b, max_a);

                let blend = BLENDFUNCTION {
                    BlendOp: AC_SRC_OVER as u8,
                    BlendFlags: 0,
                    SourceConstantAlpha: 255,
                    AlphaFormat: AC_SRC_ALPHA as u8,
                };
                let _ = GdiAlphaBlend(
                    hdc,
                    thumb_rc.left,
                    thumb_rc.top,
                    w,
                    h,
                    surf.dc,
                    0,
                    0,
                    w,
                    h,
                    blend,
                );
            });
            true
        }
        _ => false,
    }
}

pub unsafe fn draw_window_nc_scrollbars(hwnd: HWND, dpi: u32, is_dark: bool) -> bool {
    const STATE_PRESSED: u32 = 0x0000_0008;
    const STATE_HOTTRACKED: u32 = 0x0000_0080;
    const STATE_INVISIBLE: u32 = 0x0000_8000;

    if hwnd.0.is_null() {
        return false;
    }
    let mut wr = RECT::default();
    if GetWindowRect(hwnd, &mut wr).is_err() {
        return false;
    }
    let hdc = GetWindowDC(hwnd);
    if hdc.is_invalid() {
        return false;
    }

    let mut drawn = false;
    for (obj_id, is_vert) in [(OBJID_VSCROLL, true), (OBJID_HSCROLL, false)] {
        let mut sbi = SCROLLBARINFO {
            cbSize: std::mem::size_of::<SCROLLBARINFO>() as u32,
            ..Default::default()
        };
        if GetScrollBarInfo(hwnd, obj_id, &mut sbi).is_ok()
            && (sbi.rgstate[0] & STATE_INVISIBLE) == 0
            && sbi.rcScrollBar.right > sbi.rcScrollBar.left
            && sbi.rcScrollBar.bottom > sbi.rcScrollBar.top
        {
            let sb_local = RECT {
                left: sbi.rcScrollBar.left - wr.left,
                top: sbi.rcScrollBar.top - wr.top,
                right: sbi.rcScrollBar.right - wr.left,
                bottom: sbi.rcScrollBar.bottom - wr.top,
            };
            let sb_w = sb_local.right - sb_local.left;
            let sb_h = sb_local.bottom - sb_local.top;
            if sb_w <= 0 || sb_h <= 0 || sb_w > 2048 || sb_h > 2048 {
                continue;
            }

            let thumb_state = if (sbi.rgstate[3] & STATE_PRESSED) != 0 {
                3
            } else if (sbi.rgstate[3] & STATE_HOTTRACKED) != 0 {
                2
            } else {
                1
            };

            let thumb_local = if is_vert {
                RECT {
                    left: 0,
                    top: sbi.xyThumbTop,
                    right: sb_w,
                    bottom: sbi.xyThumbBottom,
                }
            } else {
                RECT {
                    left: sbi.xyThumbTop,
                    top: 0,
                    right: sbi.xyThumbBottom,
                    bottom: sb_h,
                }
            };

            with_scrollbar_surface(sb_w, sb_h, |surf| {
                let stride_px = surf.width as usize;
                let slice =
                    std::slice::from_raw_parts_mut(surf.bits, stride_px * (sb_h as usize) * 4);
                slice.fill(0);

                if thumb_local.right > thumb_local.left && thumb_local.bottom > thumb_local.top {
                    let hot_or_pressed = matches!(thumb_state, 2 | 3);
                    let capsule =
                        compute_capsule_thumb_rect(thumb_local, is_vert, hot_or_pressed, dpi);
                    let cw = capsule.right - capsule.left;
                    let ch = capsule.bottom - capsule.top;
                    if cw > 0
                        && ch > 0
                        && capsule.left >= 0
                        && capsule.top >= 0
                        && capsule.right <= sb_w
                        && capsule.bottom <= sb_h
                    {
                        let (r, g, b, max_a) = scrollbar_thumb_color(thumb_state, is_dark);
                        let start_off =
                            ((capsule.top as usize) * stride_px + (capsule.left as usize)) * 4;
                        if start_off < slice.len() {
                            rasterize_capsule_premul_bgra(
                                &mut slice[start_off..],
                                stride_px,
                                cw,
                                ch,
                                r,
                                g,
                                b,
                                max_a,
                            );
                        }
                    }
                }

                let _ = BitBlt(
                    hdc,
                    sb_local.left,
                    sb_local.top,
                    sb_w,
                    sb_h,
                    surf.dc,
                    0,
                    0,
                    SRCCOPY,
                );
            });
            drawn = true;
        }
    }

    let _ = ReleaseDC(hwnd, hdc);
    drawn
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_capsule_sdf_premultiplied_bgra_corners_transparent_center_opaque() {
        let w = 8;
        let h = 32;
        let mut buf = vec![0u8; (w * h * 4) as usize];
        rasterize_capsule_premul_bgra(&mut buf, w as usize, w, h, 255, 255, 255, 160);

        // Top-left pixel (0,0) outside capsule radius must be transparent
        assert_eq!(buf[3], 0);
        // Center pixel (4, 16) inside capsule must have full max_alpha and premultiplied white
        let center = ((16 * w + 4) * 4) as usize;
        assert_eq!(buf[center + 3], 160);
        assert_eq!(buf[center], 160);
    }

    #[test]
    fn test_scrollbar_thumb_rect_widens_on_hover_and_centers() {
        let track = RECT {
            left: 0,
            top: 0,
            right: 17,
            bottom: 200,
        };
        let rest = compute_capsule_thumb_rect(track, true, false, 96);
        let hot = compute_capsule_thumb_rect(track, true, true, 96);
        assert_eq!(rest.right - rest.left, 5);
        assert_eq!(hot.right - hot.left, 8);
        assert_eq!(rest.left, 6);
        assert_eq!(hot.left, 4);
        assert_eq!(rest.top, 2);
        assert_eq!(rest.bottom, 198);
    }

    #[test]
    fn test_scrollbar_colors_adapt_to_dark_and_light_theme() {
        let dark_rest = scrollbar_thumb_color(1, true);
        let dark_hot = scrollbar_thumb_color(2, true);
        assert_eq!(dark_rest.0, 255);
        assert!(dark_hot.3 > dark_rest.3);

        let light_rest = scrollbar_thumb_color(1, false);
        assert!(light_rest.0 < 40);
        assert!(light_rest.3 > 50);
    }
}
