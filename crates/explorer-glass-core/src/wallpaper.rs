use std::collections::HashMap;
use std::ffi::c_void;
use std::path::{Path, PathBuf};

use windows::core::{PCWSTR, PWSTR};
use windows::Foundation::Numerics::Matrix3x2;
use windows::Win32::Foundation::{BOOL, COLORREF, GENERIC_READ, LPARAM, RECT};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT, D2D_RECT_F, D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    ID2D1Bitmap, ID2D1BitmapBrush1, D2D1_ANTIALIAS_MODE_ALIASED, D2D1_BITMAP_BRUSH_PROPERTIES1,
    D2D1_BITMAP_OPTIONS_NONE, D2D1_BITMAP_PROPERTIES1, D2D1_BRUSH_PROPERTIES,
    D2D1_EXTEND_MODE_WRAP, D2D1_INTERPOLATION_MODE_LINEAR,
};
use windows::Win32::Graphics::DirectComposition::IDCompositionSurface;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM,
};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, GetSysColor, COLOR_DESKTOP, HDC, HMONITOR, MONITORINFO,
};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICImagingFactory,
    WICBitmapDitherTypeNone, WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoTaskMemFree, CLSCTX_ALL, CLSCTX_INPROC_SERVER,
};
use windows::Win32::UI::Shell::{
    DesktopWallpaper, IDesktopWallpaper, DESKTOP_WALLPAPER_POSITION, DWPOS_CENTER, DWPOS_FILL,
    DWPOS_FIT, DWPOS_SPAN, DWPOS_STRETCH, DWPOS_TILE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    SystemParametersInfoW, SPI_GETDESKWALLPAPER, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
};

use crate::graphics::{GlassError, GlassGraphicsContext};

const MAX_WALLPAPER_DIM: u32 = 4096;
const MAX_DECODE_DIM: u32 = 16384;

#[derive(Clone)]
pub struct CachedWallpaper {
    pub surface: IDCompositionSurface,
    pub virtual_rect: RECT,
    pub surface_size: (u32, u32),
    pub has_image: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WallpaperPosition {
    Center,
    Tile,
    Stretch,
    Fit,
    Fill,
    Span,
}

impl From<DESKTOP_WALLPAPER_POSITION> for WallpaperPosition {
    fn from(pos: DESKTOP_WALLPAPER_POSITION) -> Self {
        match pos {
            DWPOS_CENTER => Self::Center,
            DWPOS_TILE => Self::Tile,
            DWPOS_STRETCH => Self::Stretch,
            DWPOS_FIT => Self::Fit,
            DWPOS_FILL => Self::Fill,
            DWPOS_SPAN => Self::Span,
            _ => Self::Fill,
        }
    }
}

/// Computes the GPU surface dimensions for the virtual desktop wallpaper, capping the longest side at `2560`
/// while preserving aspect ratio.
pub fn compute_wallpaper_surface_size(vw: i32, vh: i32) -> (u32, u32) {
    let w = vw.max(1) as u32;
    let h = vh.max(1) as u32;
    let max_side = w.max(h);
    if max_side <= MAX_WALLPAPER_DIM {
        return (w, h);
    }
    let scale = (MAX_WALLPAPER_DIM as f64) / (max_side as f64);
    let sw = ((w as f64) * scale).round().max(1.0) as u32;
    let sh = ((h as f64) * scale).round().max(1.0) as u32;
    (sw, sh)
}

/// Computes `(src_rect, dst_rect)` for drawing a wallpaper bitmap of `(img_w, img_h)` into `dest`
/// under the given `WallpaperPosition`. Returns `None` for `Tile`, which uses a wrap-tiled brush.
pub fn compute_wallpaper_draw_rects(
    img_w: f32,
    img_h: f32,
    dest: D2D_RECT_F,
    pos: WallpaperPosition,
    surf_scale_x: f32,
    surf_scale_y: f32,
) -> Option<(D2D_RECT_F, D2D_RECT_F)> {
    if img_w <= 0.0 || img_h <= 0.0 {
        return None;
    }
    let dw = (dest.right - dest.left).max(1.0);
    let dh = (dest.bottom - dest.top).max(1.0);

    match pos {
        WallpaperPosition::Tile => None,
        WallpaperPosition::Stretch => Some((
            D2D_RECT_F {
                left: 0.0,
                top: 0.0,
                right: img_w,
                bottom: img_h,
            },
            dest,
        )),
        WallpaperPosition::Fill | WallpaperPosition::Span => {
            let scale = (dw / img_w).max(dh / img_h);
            let src_w = (dw / scale).min(img_w);
            let src_h = (dh / scale).min(img_h);
            let sx0 = ((img_w - src_w) * 0.5).max(0.0);
            let sy0 = ((img_h - src_h) * 0.5).max(0.0);
            Some((
                D2D_RECT_F {
                    left: sx0,
                    top: sy0,
                    right: sx0 + src_w,
                    bottom: sy0 + src_h,
                },
                dest,
            ))
        }
        WallpaperPosition::Fit => {
            let scale = (dw / img_w).min(dh / img_h);
            let fit_w = img_w * scale;
            let fit_h = img_h * scale;
            let dx0 = dest.left + (dw - fit_w) * 0.5;
            let dy0 = dest.top + (dh - fit_h) * 0.5;
            Some((
                D2D_RECT_F {
                    left: 0.0,
                    top: 0.0,
                    right: img_w,
                    bottom: img_h,
                },
                D2D_RECT_F {
                    left: dx0,
                    top: dy0,
                    right: dx0 + fit_w,
                    bottom: dy0 + fit_h,
                },
            ))
        }
        WallpaperPosition::Center => {
            let scaled_w = img_w * surf_scale_x.max(0.01);
            let scaled_h = img_h * surf_scale_y.max(0.01);
            let vis_w = scaled_w.min(dw);
            let vis_h = scaled_h.min(dh);
            let src_w = (vis_w / surf_scale_x.max(0.01)).min(img_w);
            let src_h = (vis_h / surf_scale_y.max(0.01)).min(img_h);
            let sx0 = ((img_w - src_w) * 0.5).max(0.0);
            let sy0 = ((img_h - src_h) * 0.5).max(0.0);
            let dx0 = dest.left + (dw - vis_w) * 0.5;
            let dy0 = dest.top + (dh - vis_h) * 0.5;
            Some((
                D2D_RECT_F {
                    left: sx0,
                    top: sy0,
                    right: sx0 + src_w,
                    bottom: sy0 + src_h,
                },
                D2D_RECT_F {
                    left: dx0,
                    top: dy0,
                    right: dx0 + vis_w,
                    bottom: dy0 + vis_h,
                },
            ))
        }
    }
}

struct CoTaskPwstr(PWSTR);

impl CoTaskPwstr {
    fn to_string_nonempty(&self) -> Option<String> {
        if self.0.is_null() {
            return None;
        }
        // SAFETY: `self.0` is a valid null-terminated UTF-16 string allocated by COM `CoTaskMemAlloc`.
        let s = unsafe { self.0.to_string().ok()? };
        let trimmed = s.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    }
}

impl Drop for CoTaskPwstr {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: Freeing COM-allocated string via `CoTaskMemFree`.
            unsafe {
                CoTaskMemFree(Some(self.0.0 as *const c_void));
            }
            self.0 = PWSTR::null();
        }
    }
}

fn colorref_to_d2d(cr: COLORREF) -> D2D1_COLOR_F {
    let raw = cr.0;
    let r = (raw & 0xFF) as f32 / 255.0;
    let g = ((raw >> 8) & 0xFF) as f32 / 255.0;
    let b = ((raw >> 16) & 0xFF) as f32 / 255.0;
    D2D1_COLOR_F { r, g, b, a: 1.0 }
}

struct DesktopWallpaperLayout {
    bg_color: D2D1_COLOR_F,
    position: WallpaperPosition,
    monitors: Vec<(RECT, Option<PathBuf>)>,
}

fn fallback_wallpaper_path() -> Option<PathBuf> {
    let mut buf = [0u16; 1024];
    // SAFETY: Querying current user desktop wallpaper file path via `SystemParametersInfoW(SPI_GETDESKWALLPAPER)`.
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETDESKWALLPAPER,
            buf.len() as u32,
            Some(buf.as_mut_ptr() as *mut c_void),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
        .is_ok()
    };
    if ok {
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let s = String::from_utf16_lossy(&buf[..len]);
        let trimmed = s.trim();
        if !trimmed.is_empty() {
            let p = PathBuf::from(trimmed);
            if p.is_file() {
                return Some(p);
            }
        }
    }

    if let Some(appdata) = std::env::var_os("APPDATA") {
        let transcoded = PathBuf::from(appdata)
            .join("Microsoft")
            .join("Windows")
            .join("Themes")
            .join("TranscodedWallpaper");
        if transcoded.is_file() {
            return Some(transcoded);
        }
    }
    None
}

unsafe extern "system" fn enum_display_monitor_rects_proc(
    hmon: HMONITOR,
    _hdc: HDC,
    _lprc: *mut RECT,
    lparam: LPARAM,
) -> BOOL {
    // SAFETY: `lparam` points to a valid `Vec<RECT>` for the synchronous `EnumDisplayMonitors` call.
    let rects = unsafe { &mut *(lparam.0 as *mut Vec<RECT>) };
    let mut mi = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: `hmon` is a valid monitor handle and `mi.cbSize` is initialized.
    if unsafe { GetMonitorInfoW(hmon, &mut mi).as_bool() } {
        let rc = mi.rcMonitor;
        if rc.right > rc.left && rc.bottom > rc.top {
            rects.push(rc);
        }
    }
    BOOL(1)
}

fn enumerate_active_monitor_rects() -> Vec<RECT> {
    let _dpi = crate::geometry::DpiContextGuard::enter_pm_v2();
    let mut rects: Vec<RECT> = Vec::new();
    // SAFETY: `enum_display_monitor_rects_proc` and `rects` remain valid during `EnumDisplayMonitors`.
    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(enum_display_monitor_rects_proc),
            LPARAM(&mut rects as *mut Vec<RECT> as isize),
        );
    }
    rects
}

fn query_desktop_wallpaper_layout(virtual_rect: RECT) -> DesktopWallpaperLayout {
    let _dpi = crate::geometry::DpiContextGuard::enter_pm_v2();
    // SAFETY: Querying system desktop background color via `GetSysColor(COLOR_DESKTOP)`.
    let fallback_bg = colorref_to_d2d(COLORREF(unsafe { GetSysColor(COLOR_DESKTOP) }));

    // SAFETY: Querying Windows `IDesktopWallpaper` COM interface for per-monitor wallpaper paths and rects.
    let com_layout = unsafe {
        CoCreateInstance::<_, IDesktopWallpaper>(&DesktopWallpaper, None, CLSCTX_ALL)
            .ok()
            .and_then(|wp| {
                let bg = wp.GetBackgroundColor().map(colorref_to_d2d).unwrap_or(fallback_bg);
                let pos = wp
                    .GetPosition()
                    .map(WallpaperPosition::from)
                    .unwrap_or(WallpaperPosition::Fill);
                let count = wp.GetMonitorDevicePathCount().ok()?;
                let mut monitors = Vec::with_capacity(count as usize);
                for idx in 0..count {
                    let Ok(mon_id) = wp.GetMonitorDevicePathAt(idx) else {
                        continue;
                    };
                    let _mon_guard = CoTaskPwstr(mon_id);
                    let Ok(rc) = wp.GetMonitorRECT(PCWSTR(mon_id.0)) else {
                        continue;
                    };
                    if rc.right <= rc.left || rc.bottom <= rc.top {
                        continue;
                    }
                    let path_opt = wp.GetWallpaper(PCWSTR(mon_id.0)).ok().and_then(|p| {
                        let guard = CoTaskPwstr(p);
                        guard.to_string_nonempty().map(PathBuf::from).filter(|pb| pb.is_file())
                    });
                    monitors.push((rc, path_opt));
                }
                if monitors.is_empty() {
                    return None;
                }
                if pos == WallpaperPosition::Span {
                    let span_path = monitors.iter().find_map(|(_, p)| p.clone());
                    return Some(DesktopWallpaperLayout {
                        bg_color: bg,
                        position: WallpaperPosition::Span,
                        monitors: vec![(virtual_rect, span_path)],
                    });
                }
                Some(DesktopWallpaperLayout {
                    bg_color: bg,
                    position: pos,
                    monitors,
                })
            })
    };

    if let Some(mut layout) = com_layout {
        let default_path = layout
            .monitors
            .iter()
            .find_map(|(_, p)| p.clone())
            .or_else(fallback_wallpaper_path);
        if let Some(ref fb) = default_path {
            for (_, p) in &mut layout.monitors {
                if p.is_none() {
                    *p = Some(fb.clone());
                }
            }
        }
        if layout.position != WallpaperPosition::Span {
            for active_rc in enumerate_active_monitor_rects() {
                let already_covered = layout.monitors.iter().any(|(rc, _)| {
                    rc.left == active_rc.left
                        && rc.top == active_rc.top
                        && rc.right == active_rc.right
                        && rc.bottom == active_rc.bottom
                });
                if !already_covered {
                    layout.monitors.push((active_rc, default_path.clone()));
                }
            }
        }
        return layout;
    }

    let fb = fallback_wallpaper_path();
    let active_rects = enumerate_active_monitor_rects();
    let monitors = if active_rects.is_empty() {
        vec![(virtual_rect, fb)]
    } else {
        active_rects.into_iter().map(|rc| (rc, fb.clone())).collect()
    };

    DesktopWallpaperLayout {
        bg_color: fallback_bg,
        position: WallpaperPosition::Fill,
        monitors,
    }
}

fn decode_image_pbgra(path: &Path) -> Option<(u32, u32, Vec<u8>)> {
    let mut wide: Vec<u16> = path.as_os_str().to_string_lossy().encode_utf16().collect();
    wide.push(0);

    // SAFETY: Decoding wallpaper image file to 32bpp premultiplied BGRA via Windows Imaging Component (WIC).
    unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        let decoder = factory
            .CreateDecoderFromFilename(
                PCWSTR(wide.as_ptr()),
                None,
                GENERIC_READ,
                WICDecodeMetadataCacheOnDemand,
            )
            .ok()?;
        let frame = decoder.GetFrame(0).ok()?;
        let converter = factory.CreateFormatConverter().ok()?;
        converter
            .Initialize(
                &frame,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )
            .ok()?;

        let mut w = 0u32;
        let mut h = 0u32;
        converter.GetSize(&mut w, &mut h).ok()?;
        if w == 0 || h == 0 || w > MAX_DECODE_DIM || h > MAX_DECODE_DIM {
            return None;
        }
        let stride = w.checked_mul(4)?;
        let len = (stride as usize).checked_mul(h as usize)?;
        let mut pixels = vec![0u8; len];
        converter.CopyPixels(std::ptr::null(), stride, &mut pixels).ok()?;
        Some((w, h, pixels))
    }
}

/// Renders the current desktop wallpaper across `virtual_rect` into an opaque `IDCompositionSurface`.
pub fn build_wallpaper_surface(
    ctx: &GlassGraphicsContext,
    virtual_rect: RECT,
) -> Result<CachedWallpaper, GlassError> {
    let vw = (virtual_rect.right - virtual_rect.left).max(1);
    let vh = (virtual_rect.bottom - virtual_rect.top).max(1);
    let (sw, sh) = compute_wallpaper_surface_size(vw, vh);
    let sx = (sw as f32) / (vw as f32);
    let sy = (sh as f32) / (vh as f32);

    let layout = query_desktop_wallpaper_layout(virtual_rect);
    let mut decoded_cache: HashMap<PathBuf, (u32, u32, Vec<u8>)> = HashMap::new();
    for (_, opt_path) in &layout.monitors {
        if let Some(path) = opt_path {
            if !decoded_cache.contains_key(path) {
                if let Some(img) = decode_image_pbgra(path) {
                    decoded_cache.insert(path.clone(), img);
                }
            }
        }
    }
    let has_image = !decoded_cache.is_empty();

    // SAFETY: Creating a DirectComposition surface sized to `(sw, sh)` for cached desktop wallpaper rendering.
    let surface = unsafe {
        ctx.desktop_device().CreateSurface(
            sw,
            sh,
            DXGI_FORMAT_B8G8R8A8_UNORM,
            DXGI_ALPHA_MODE_PREMULTIPLIED,
        )?
    };

    let bg_color = layout.bg_color;
    let position = layout.position;
    let vx = virtual_rect.left as f32;
    let vy = virtual_rect.top as f32;

    ctx.draw_surface(&surface, |dc| {
        // SAFETY: Inside active D2D1 `BeginDraw`/`EndDraw` transaction on `surface`.
        unsafe {
            dc.Clear(Some(&bg_color));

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

            for (mon_rc, opt_path) in &layout.monitors {
                let Some(path) = opt_path else {
                    continue;
                };
                let Some((img_w, img_h, pixels)) = decoded_cache.get(path) else {
                    continue;
                };

                let dst_mon = D2D_RECT_F {
                    left: ((mon_rc.left as f32) - vx) * sx,
                    top: ((mon_rc.top as f32) - vy) * sy,
                    right: ((mon_rc.right as f32) - vx) * sx,
                    bottom: ((mon_rc.bottom as f32) - vy) * sy,
                };
                if dst_mon.right <= dst_mon.left || dst_mon.bottom <= dst_mon.top {
                    continue;
                }

                let bmp1 = dc.CreateBitmap(
                    D2D_SIZE_U {
                        width: *img_w,
                        height: *img_h,
                    },
                    Some(pixels.as_ptr() as *const _),
                    (*img_w) * 4,
                    &bmp_props,
                )?;
                let bmp: ID2D1Bitmap = bmp1.into();

                dc.PushAxisAlignedClip(&dst_mon, D2D1_ANTIALIAS_MODE_ALIASED);
                if let Some((src_rc, dst_rc)) = compute_wallpaper_draw_rects(
                    *img_w as f32,
                    *img_h as f32,
                    dst_mon,
                    position,
                    sx,
                    sy,
                ) {
                    dc.DrawBitmap(
                        &bmp,
                        Some(&dst_rc),
                        1.0,
                        D2D1_INTERPOLATION_MODE_LINEAR,
                        Some(&src_rc),
                        None,
                    );
                } else {
                    let brush_props = D2D1_BITMAP_BRUSH_PROPERTIES1 {
                        extendModeX: D2D1_EXTEND_MODE_WRAP,
                        extendModeY: D2D1_EXTEND_MODE_WRAP,
                        ..Default::default()
                    };
                    let brush: ID2D1BitmapBrush1 = dc.CreateBitmapBrush(
                        &bmp,
                        Some(&brush_props),
                        Some(&D2D1_BRUSH_PROPERTIES {
                            opacity: 1.0,
                            transform: Matrix3x2 {
                                M11: sx,
                                M12: 0.0,
                                M21: 0.0,
                                M22: sy,
                                M31: dst_mon.left,
                                M32: dst_mon.top,
                            },
                        }),
                    )?;
                    dc.FillRectangle(&dst_mon, &brush);
                }
                dc.PopAxisAlignedClip();
            }
        }
        Ok(())
    })?;

    Ok(CachedWallpaper {
        surface,
        virtual_rect,
        surface_size: (sw, sh),
        has_image,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_compute_wallpaper_surface_size() {
        assert_eq!(compute_wallpaper_surface_size(1920, 1080), (1920, 1080));
        assert_eq!(compute_wallpaper_surface_size(2560, 1440), (2560, 1440));
        assert_eq!(compute_wallpaper_surface_size(3840, 2160), (3840, 2160));
        assert_eq!(compute_wallpaper_surface_size(5760, 1080), (4096, 768));
        assert_eq!(compute_wallpaper_surface_size(0, -10), (1, 1));
    }

    #[test]
    fn test_compute_wallpaper_draw_rects_all_modes() {
        let dest = D2D_RECT_F {
            left: 0.0,
            top: 0.0,
            right: 1920.0,
            bottom: 1080.0,
        };

        assert!(compute_wallpaper_draw_rects(800.0, 600.0, dest, WallpaperPosition::Tile, 1.0, 1.0).is_none());

        let (src_stretch, dst_stretch) =
            compute_wallpaper_draw_rects(800.0, 600.0, dest, WallpaperPosition::Stretch, 1.0, 1.0)
                .unwrap();
        assert_eq!((src_stretch.right, src_stretch.bottom), (800.0, 600.0));
        assert_eq!((dst_stretch.right, dst_stretch.bottom), (1920.0, 1080.0));

        // 1000x1000 square into 1920x1080 Fill: crops vertically to 1000 x 562.5 centered.
        let (src_fill, dst_fill) =
            compute_wallpaper_draw_rects(1000.0, 1000.0, dest, WallpaperPosition::Fill, 1.0, 1.0)
                .unwrap();
        assert_eq!(dst_fill.right - dst_fill.left, 1920.0);
        assert!((src_fill.left - 0.0).abs() < 0.01);
        assert!((src_fill.right - 1000.0).abs() < 0.01);
        assert!(((src_fill.bottom - src_fill.top) - 562.5).abs() < 0.1);

        // Span behaves identically to Fill.
        let (src_span, _) =
            compute_wallpaper_draw_rects(1000.0, 1000.0, dest, WallpaperPosition::Span, 1.0, 1.0)
                .unwrap();
        assert!(((src_span.bottom - src_span.top) - 562.5).abs() < 0.1);

        // 1000x1000 square into 1920x1080 Fit: 1080x1080 centered horizontally at x=420.
        let (_, dst_fit) =
            compute_wallpaper_draw_rects(1000.0, 1000.0, dest, WallpaperPosition::Fit, 1.0, 1.0)
                .unwrap();
        assert!((dst_fit.left - 420.0).abs() < 0.1);
        assert!((dst_fit.right - 1500.0).abs() < 0.1);

        // 800x600 Center at 1:1 scale into 1920x1080: centered at (560, 240).
        let (src_ctr, dst_ctr) =
            compute_wallpaper_draw_rects(800.0, 600.0, dest, WallpaperPosition::Center, 1.0, 1.0)
                .unwrap();
        assert_eq!((src_ctr.right, src_ctr.bottom), (800.0, 600.0));
        assert!((dst_ctr.left - 560.0).abs() < 0.1);
        assert!((dst_ctr.top - 240.0).abs() < 0.1);
    }
}
