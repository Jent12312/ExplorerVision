use std::cell::RefCell;
use std::ffi::c_void;

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GdiAlphaBlend, SelectObject,
    AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION, DIB_RGB_COLORS,
    HBITMAP, HDC, HGDIOBJ,
};

struct PanelScratchSurface {
    width: i32,
    height: i32,
    dc: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u8,
}

const PERSISTENT_MAX_W: i32 = 1024;
const PERSISTENT_MAX_H: i32 = 128;

impl PanelScratchSurface {
    unsafe fn create(w: i32, h: i32) -> Option<Self> {
        let w = w.clamp(16, 2048);
        let h = h.clamp(16, 512);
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
        let next_w = w.max(self.width).clamp(16, PERSISTENT_MAX_W);
        let next_h = h.max(self.height).clamp(16, PERSISTENT_MAX_H);
        if let Some(next) = Self::create(next_w, next_h) {
            *self = next;
            true
        } else {
            false
        }
    }
}

impl Drop for PanelScratchSurface {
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
    static PANEL_SURFACE: RefCell<Option<PanelScratchSurface>> = const { RefCell::new(None) };
}

pub fn release_thread_scratch() {
    PANEL_SURFACE.with(|cell| {
        if let Ok(mut b) = cell.try_borrow_mut() {
            *b = None;
        }
    });
}

#[inline]
pub fn premul_bgra(r: u8, g: u8, b: u8, a: u8) -> [u8; 4] {
    let aa = a as u32;
    let pb = ((b as u32 * aa + 127) / 255) as u8;
    let pg = ((g as u32 * aa + 127) / 255) as u8;
    let pr = ((r as u32 * aa + 127) / 255) as u8;
    [pb, pg, pr, a]
}

pub fn panel_border_rgba(focused: bool, hovered: bool, is_dark: bool) -> (u8, u8, u8, u8) {
    if is_dark {
        let a = if focused {
            96
        } else if hovered {
            72
        } else {
            36
        };
        (255, 255, 255, a)
    } else {
        let a = if focused {
            102
        } else if hovered {
            72
        } else {
            40
        };
        (20, 24, 32, a)
    }
}

pub fn panel_hover_rgba(pressed: bool, is_dark: bool) -> (u8, u8, u8, u8) {
    if is_dark {
        (255, 255, 255, if pressed { 36 } else { 20 })
    } else {
        (20, 24, 32, if pressed { 30 } else { 16 })
    }
}

pub fn file_tab_colors(hovered: bool, pressed: bool, is_dark: bool) -> ((u8, u8, u8, u8), (u8, u8, u8, u8)) {
    // Accent violet (#8b5cf6) airy border + optional light translucent fill on hover/pressed
    let border = if pressed || hovered {
        if is_dark {
            (167, 139, 250, 190)
        } else {
            (124, 58, 237, 185)
        }
    } else if is_dark {
        (139, 92, 246, 115)
    } else {
        (124, 58, 237, 115)
    };
    let fill = if pressed {
        (139, 92, 246, 56)
    } else if hovered {
        (139, 92, 246, 36)
    } else {
        (139, 92, 246, 0)
    };
    (border, fill)
}

unsafe fn blend_dib_with_surface(
    surf: &mut PanelScratchSurface,
    hdc: HDC,
    rc: RECT,
    w: i32,
    h: i32,
    fill_fn: impl FnOnce(&mut [u8], usize),
) {
    let stride_bytes = (surf.width as usize) * 4;
    let total_bytes = stride_bytes * (h as usize);
    let slice = std::slice::from_raw_parts_mut(surf.bits, total_bytes);
    slice.fill(0);
    fill_fn(slice, stride_bytes);

    let blend = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: 255,
        AlphaFormat: AC_SRC_ALPHA as u8,
    };
    let _ = GdiAlphaBlend(hdc, rc.left, rc.top, w, h, surf.dc, 0, 0, w, h, blend);
}

unsafe fn blend_dib_rect(hdc: HDC, rc: RECT, w: i32, h: i32, fill_fn: impl FnOnce(&mut [u8], usize)) {
    if hdc.is_invalid() || w <= 0 || h <= 0 || w > 2048 || h > 512 {
        return;
    }
    if w > PERSISTENT_MAX_W || h > PERSISTENT_MAX_H {
        if let Some(mut temp) = PanelScratchSurface::create(w, h) {
            blend_dib_with_surface(&mut temp, hdc, rc, w, h, fill_fn);
        }
        return;
    }
    PANEL_SURFACE.with(|cell| {
        let mut borrow = cell.borrow_mut();
        if borrow.is_none() {
            *borrow = PanelScratchSurface::create(
                w.clamp(64, PERSISTENT_MAX_W),
                h.clamp(32, PERSISTENT_MAX_H),
            );
        }
        let Some(surf) = borrow.as_mut() else {
            return;
        };
        if !surf.ensure_size(w, h) {
            return;
        }
        blend_dib_with_surface(surf, hdc, rc, w, h, fill_fn);
    });
}

fn draw_rounded_border_in_buf(
    buf: &mut [u8],
    stride_bytes: usize,
    w: i32,
    h: i32,
    border: (u8, u8, u8, u8),
    fill: (u8, u8, u8, u8),
) {
    let b_px = premul_bgra(border.0, border.1, border.2, border.3);
    let f_px = premul_bgra(fill.0, fill.1, fill.2, fill.3);
    for y in 0..h {
        let row = (y as usize) * stride_bytes;
        for x in 0..w {
            let is_corner = (x == 0 || x == w - 1) && (y == 0 || y == h - 1);
            if is_corner {
                continue;
            }
            let is_edge = x == 0
                || x == w - 1
                || y == 0
                || y == h - 1
                || ((x == 1 || x == w - 2) && (y == 1 || y == h - 2));
            let px = if is_edge {
                b_px
            } else if fill.3 > 0 {
                f_px
            } else {
                continue;
            };
            let off = row + (x as usize) * 4;
            buf[off..off + 4].copy_from_slice(&px);
        }
    }
}

pub unsafe fn draw_glass_input_border(
    hdc: HDC,
    rc: RECT,
    focused: bool,
    hovered: bool,
    is_dark: bool,
) {
    let w = rc.right - rc.left;
    let h = rc.bottom - rc.top;
    let border = panel_border_rgba(focused, hovered, is_dark);
    blend_dib_rect(hdc, rc, w, h, |buf, stride| {
        draw_rounded_border_in_buf(buf, stride, w, h, border, (0, 0, 0, 0));
    });
}

extern "C" {
    fn et_fill_u32_rect(dst: *mut u32, stride_px: usize, w: i32, h: i32, bgra: u32);
}

pub unsafe fn draw_glass_divider(hdc: HDC, rc: RECT, vertical: bool, is_dark: bool) {
    let w = rc.right - rc.left;
    let h = rc.bottom - rc.top;
    if w <= 0 || h <= 0 {
        return;
    }
    let (r, g, b, a) = if is_dark {
        (255u8, 255u8, 255u8, 26u8)
    } else {
        (0u8, 0u8, 0u8, 26u8)
    };
    let px = u32::from_le_bytes(premul_bgra(r, g, b, a));
    let line_rc = if vertical {
        RECT {
            left: rc.right - 1,
            top: rc.top + 3.min(h / 4),
            right: rc.right,
            bottom: (rc.bottom - 3.min(h / 4)).max(rc.top + 1),
        }
    } else {
        RECT {
            left: rc.left,
            top: rc.bottom - 1,
            right: rc.right,
            bottom: rc.bottom,
        }
    };
    let lw = (line_rc.right - line_rc.left).max(1);
    let lh = (line_rc.bottom - line_rc.top).max(1);
    blend_dib_rect(hdc, line_rc, lw, lh, |buf, stride| {
        // SAFETY: `buf` is a 4-byte-aligned DIB section covering `stride * lh` bytes.
        et_fill_u32_rect(buf.as_mut_ptr() as *mut u32, stride / 4, lw, lh, px);
    });
}

pub unsafe fn draw_glass_hover_fill(hdc: HDC, rc: RECT, pressed: bool, is_dark: bool) {
    let w = rc.right - rc.left;
    let h = rc.bottom - rc.top;
    let fill = panel_hover_rgba(pressed, is_dark);
    let px = u32::from_le_bytes(premul_bgra(fill.0, fill.1, fill.2, fill.3));
    blend_dib_rect(hdc, rc, w, h, |buf, stride| {
        // SAFETY: `buf` is a 4-byte-aligned DIB section covering `stride * h` bytes.
        et_fill_u32_rect(buf.as_mut_ptr() as *mut u32, stride / 4, w, h, px);
    });
}

pub unsafe fn draw_file_tab_glass(
    hdc: HDC,
    rc: RECT,
    hovered: bool,
    pressed: bool,
    is_dark: bool,
) {
    let w = rc.right - rc.left;
    let h = rc.bottom - rc.top;
    let (border, fill) = file_tab_colors(hovered, pressed, is_dark);
    blend_dib_rect(hdc, rc, w, h, |buf, stride| {
        draw_rounded_border_in_buf(buf, stride, w, h, border, fill);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_panel_glass_alpha_bounds_and_theme_colors() {
        let rest_d = panel_border_rgba(false, false, true);
        let focus_d = panel_border_rgba(true, false, true);
        assert!(focus_d.3 > rest_d.3);
        assert_eq!(rest_d.0, 255);

        let rest_l = panel_border_rgba(false, false, false);
        assert!(rest_l.0 < 40);

        let (ft_border, ft_fill_rest) = file_tab_colors(false, false, true);
        assert_eq!(ft_fill_rest.3, 0); // No solid opaque fill at rest
        assert!(ft_border.3 > 0 && ft_border.3 < 200);

        let (_, ft_fill_hover) = file_tab_colors(true, false, true);
        assert!(ft_fill_hover.3 > 0 && ft_fill_hover.3 < 64);

        let px = premul_bgra(255, 255, 255, 128);
        assert_eq!(px, [128, 128, 128, 128]);
    }
}
