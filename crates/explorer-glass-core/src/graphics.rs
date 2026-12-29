use std::fmt;
use std::sync::Mutex;

use windows::core::{Interface, Result as WinResult};
use windows::Foundation::Numerics::Matrix3x2;
use windows::Win32::Foundation::{POINT, RECT};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT, D2D_RECT_F, D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1Bitmap, ID2D1Bitmap1, ID2D1BitmapBrush1, ID2D1Device,
    ID2D1DeviceContext, ID2D1Factory1, D2D1_BITMAP_BRUSH_PROPERTIES1,
    D2D1_BITMAP_OPTIONS_CANNOT_DRAW, D2D1_BITMAP_OPTIONS_NONE, D2D1_BITMAP_OPTIONS_TARGET,
    D2D1_BITMAP_PROPERTIES1, D2D1_BRUSH_PROPERTIES, D2D1_DEVICE_CONTEXT_OPTIONS_NONE,
    D2D1_EXTEND_MODE_WRAP, D2D1_FACTORY_OPTIONS, D2D1_FACTORY_TYPE_MULTI_THREADED,
    D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL_10_0, D3D_FEATURE_LEVEL_10_1,
    D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
};
use windows::Win32::Graphics::Direct3D10::ID3D10Multithread;
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION,
};
use windows::Win32::Graphics::DirectComposition::{
    DCompositionCreateDevice3, IDCompositionDesktopDevice, IDCompositionDevice3,
    IDCompositionSurface,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM,
};
use windows::Win32::Graphics::Dxgi::{
    IDXGIDevice, IDXGIDevice3, IDXGISurface, DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET,
};

use crate::config::NoisePattern;
use crate::noise::generate_blue_noise_tile;

/// Side length in physical pixels of the single process-wide tiled Blue Noise GPU surface (1 MB BGRA).
pub const SHARED_NOISE_TILE_DIM: u32 = 512;
const BASE_NOISE_PATTERN_DIM: u32 = 256;

#[derive(Debug)]
pub enum GlassError {
    Win32(windows::core::Error),
    Dwm(String),
    DeviceLost,
    InvalidWindow,
}

impl fmt::Display for GlassError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            GlassError::Win32(e) => write!(f, "Win32 error: {e}"),
            GlassError::Dwm(s) => write!(f, "DWM error: {s}"),
            GlassError::DeviceLost => write!(f, "DXGI device lost"),
            GlassError::InvalidWindow => write!(f, "Invalid HWND"),
        }
    }
}

impl std::error::Error for GlassError {}

impl From<windows::core::Error> for GlassError {
    fn from(err: windows::core::Error) -> Self {
        if is_device_lost(&err) {
            GlassError::DeviceLost
        } else {
            GlassError::Win32(err)
        }
    }
}

pub fn is_device_lost(err: &windows::core::Error) -> bool {
    err.code() == DXGI_ERROR_DEVICE_REMOVED || err.code() == DXGI_ERROR_DEVICE_RESET
}

/// Process-wide thread-safe D3D11 + D2D1 + DirectComposition (`IDCompositionDesktopDevice` / `IDCompositionDevice3`) context.
///
/// Lock hierarchy (always acquire in this order to guarantee deadlock freedom):
/// `noise_cache` -> `d2d_context`; `wallpaper_cache`, `commit_lock`, and `d2d_context` are leaf locks.
pub struct GlassGraphicsContext {
    d3d_device: ID3D11Device,
    d2d_device: ID2D1Device,
    d2d_context: Mutex<ID2D1DeviceContext>,
    desktop_device: IDCompositionDesktopDevice,
    device3: IDCompositionDevice3,
    commit_lock: Mutex<()>,
    wallpaper_cache: Mutex<Option<crate::wallpaper::CachedWallpaper>>,
    noise_cache: Mutex<Option<(NoisePattern, IDCompositionSurface)>>,
}

// SAFETY: `d3d_device` has `ID3D10Multithread::SetMultithreadProtected(TRUE)` enabled,
// `d2d_device` is created from a `D2D1_FACTORY_TYPE_MULTI_THREADED` factory, DirectComposition
// device interfaces are free-threaded per Microsoft specification, and all mutable COM drawing /
// commit / cache operations (`d2d_context`, `commit_lock`, `wallpaper_cache`, `noise_cache`) are
// serialized via `Mutex`.
unsafe impl Send for GlassGraphicsContext {}

// SAFETY: Same invariants as `Send`: all shared accesses are either free-threaded COM methods
// (`IDCompositionDesktopDevice`, `IDCompositionDevice3`, `IDXGIDevice3::Trim`) or mutex-guarded.
unsafe impl Sync for GlassGraphicsContext {}

impl GlassGraphicsContext {
    pub fn new() -> Result<Self, GlassError> {
        let levels = [
            D3D_FEATURE_LEVEL_11_1,
            D3D_FEATURE_LEVEL_11_0,
            D3D_FEATURE_LEVEL_10_1,
            D3D_FEATURE_LEVEL_10_0,
        ];
        let mut d3d_dev: Option<ID3D11Device> = None;

        // SAFETY: Creating a BGRA-capable D3D11 device for D2D1/DirectComposition interop.
        let hr = unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                None,
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&levels),
                D3D11_SDK_VERSION,
                Some(&mut d3d_dev),
                None,
                None,
            )
        };
        if hr.is_err() {
            // SAFETY: WARP software fallback when hardware adapter is unavailable.
            unsafe {
                D3D11CreateDevice(
                    None,
                    D3D_DRIVER_TYPE_WARP,
                    None,
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    Some(&levels),
                    D3D11_SDK_VERSION,
                    Some(&mut d3d_dev),
                    None,
                    None,
                )?;
            }
        }

        let d3d_device = d3d_dev.ok_or(GlassError::DeviceLost)?;
        if let Ok(mt) = d3d_device.cast::<ID3D10Multithread>() {
            // SAFETY: Enabling D3D11 multithread protection so multiple Explorer UI threads share one device safely.
            unsafe {
                let _ = mt.SetMultithreadProtected(true);
            }
        }
        let dxgi_device: IDXGIDevice = d3d_device.cast()?;

        // SAFETY: Creating a multi-threaded D2D1 factory, device, and device context bound to `dxgi_device`.
        let (d2d_device, d2d_context) = unsafe {
            let factory: ID2D1Factory1 = D2D1CreateFactory(
                D2D1_FACTORY_TYPE_MULTI_THREADED,
                Some(&D2D1_FACTORY_OPTIONS::default()),
            )?;
            let dev = factory.CreateDevice(&dxgi_device)?;
            let ctx = dev.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
            (dev, ctx)
        };

        // SAFETY: Creating `IDCompositionDesktopDevice` and querying `IDCompositionDevice3` for filter effects.
        let (desktop_device, device3) = unsafe {
            let desktop: IDCompositionDesktopDevice = DCompositionCreateDevice3(&d2d_device)?;
            let dev3: IDCompositionDevice3 = desktop.cast()?;
            (desktop, dev3)
        };

        Ok(Self {
            d3d_device,
            d2d_device,
            d2d_context: Mutex::new(d2d_context),
            desktop_device,
            device3,
            commit_lock: Mutex::new(()),
            wallpaper_cache: Mutex::new(None),
            noise_cache: Mutex::new(None),
        })
    }

    pub fn wallpaper_surface(
        &self,
        virtual_rect: RECT,
        force_refresh: bool,
    ) -> Result<crate::wallpaper::CachedWallpaper, GlassError> {
        if !force_refresh {
            let guard = self
                .wallpaper_cache
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(cached) = guard.as_ref() {
                if cached.virtual_rect == virtual_rect {
                    return Ok(cached.clone());
                }
            }
        }
        // Build outside `wallpaper_cache` lock so WIC/COM work never blocks other threads.
        let built = crate::wallpaper::build_wallpaper_surface(self, virtual_rect)?;
        let mut guard = self
            .wallpaper_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *guard = Some(built.clone());
        Ok(built)
    }

    pub fn invalidate_wallpaper(&self) {
        let mut guard = self
            .wallpaper_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        guard.take();
    }

    /// Returns a single shared `512×512` tiled Blue Noise `IDCompositionSurface` for `pattern`.
    /// Evicts any previously cached pattern so total noise VRAM stays capped at 1 MB process-wide.
    pub fn noise_tile_surface(
        &self,
        pattern: NoisePattern,
    ) -> Result<IDCompositionSurface, GlassError> {
        let mut guard = self.noise_cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((cached_pat, surf)) = guard.as_ref() {
            if *cached_pat == pattern {
                return Ok(surf.clone());
            }
        }

        // SAFETY: Creating a single shared 512x512 DComp surface tiled 2x2 from a 256x256 Blue Noise tile.
        let surf = unsafe {
            self.desktop_device.CreateSurface(
                SHARED_NOISE_TILE_DIM,
                SHARED_NOISE_TILE_DIM,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                DXGI_ALPHA_MODE_PREMULTIPLIED,
            )?
        };
        let tile = generate_blue_noise_tile(pattern, BASE_NOISE_PATTERN_DIM);
        self.draw_surface(&surf, |dc| {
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
            // SAFETY: Uploading 256x256 premultiplied BGRA tile and tiling 2x2 into the shared 512x512 surface.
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
                    right: SHARED_NOISE_TILE_DIM as f32,
                    bottom: SHARED_NOISE_TILE_DIM as f32,
                };
                dc.FillRectangle(&fill_rect, &brush);
            }
            Ok(())
        })?;

        *guard = Some((pattern, surf.clone()));
        Ok(surf)
    }

    /// Drops cached noise tile surfaces to reclaim GPU/shared memory when surfaces become idle.
    pub fn release_cached_surfaces(&self) {
        let mut guard = self.noise_cache.lock().unwrap_or_else(|e| e.into_inner());
        guard.take();
    }

    /// Asks DXGI / the graphics driver to purge temporary internal memory buffers.
    pub fn trim(&self) {
        if let Ok(dxgi3) = self.d3d_device.cast::<IDXGIDevice3>() {
            // SAFETY: `IDXGIDevice3::Trim` is safe on a multithread-protected D3D11 device.
            unsafe {
                dxgi3.Trim();
            }
        }
    }

    pub fn d2d_device(&self) -> &ID2D1Device {
        &self.d2d_device
    }

    pub fn desktop_device(&self) -> &IDCompositionDesktopDevice {
        &self.desktop_device
    }

    pub fn device3(&self) -> &IDCompositionDevice3 {
        &self.device3
    }

    pub fn commit(&self) -> Result<(), GlassError> {
        let _guard = self.commit_lock.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: `desktop_device` is a valid live COM DirectComposition device.
        unsafe { self.desktop_device.Commit()? };
        Ok(())
    }

    /// Draws into an `IDCompositionSurface` using the mutex-protected `ID2D1DeviceContext`
    /// with guaranteed `EndDraw` on drop and exact `offset` translation for DComp atlas coordinates.
    pub fn draw_surface<F>(&self, surface: &IDCompositionSurface, draw_fn: F) -> Result<(), GlassError>
    where
        F: FnOnce(&ID2D1DeviceContext) -> WinResult<()>,
    {
        struct SurfaceEndGuard<'a> {
            surface: &'a IDCompositionSurface,
            dc: &'a ID2D1DeviceContext,
        }
        impl Drop for SurfaceEndGuard<'_> {
            fn drop(&mut self) {
                // SAFETY: Release target bitmap from `dc` and end the DComp surface draw transaction.
                unsafe {
                    self.dc.SetTarget(None);
                    let _ = self.surface.EndDraw();
                }
            }
        }

        let dc_guard = self.d2d_context.lock().unwrap_or_else(|e| e.into_inner());
        let dc: &ID2D1DeviceContext = &dc_guard;

        let mut offset = POINT::default();
        // SAFETY: `BeginDraw` returns the backing `IDXGISurface` and atlas offset; `SurfaceEndGuard` ensures `EndDraw`.
        let dxgi_surface: IDXGISurface = unsafe { surface.BeginDraw(None, &mut offset)? };
        let _guard = SurfaceEndGuard { surface, dc };

        let props = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
            ..Default::default()
        };

        // SAFETY: Wrapping `dxgi_surface` in a D2D1 target bitmap, applying atlas `offset`, and running `draw_fn`.
        unsafe {
            let target_bmp: ID2D1Bitmap1 =
                dc.CreateBitmapFromDxgiSurface(&dxgi_surface, Some(&props))?;
            dc.SetTarget(&target_bmp);
            dc.BeginDraw();
            let translation = Matrix3x2::translation(offset.x as f32, offset.y as f32);
            dc.SetTransform(&translation);
            let inner_res = draw_fn(dc);
            let end_res = dc.EndDraw(None, None);
            inner_res?;
            end_res?;
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::NoisePattern;
    use std::sync::Arc;

    #[test]
    fn test_glass_graphics_context_is_send_sync_and_trims_cleanly() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<GlassGraphicsContext>();

        let ctx = Arc::new(GlassGraphicsContext::new().expect("create GlassGraphicsContext"));
        let ctx_a = Arc::clone(&ctx);
        let ctx_b = Arc::clone(&ctx);

        let t1 = std::thread::spawn(move || {
            let s = ctx_a
                .noise_tile_surface(NoisePattern::FineSand)
                .expect("noise tile thread 1");
            ctx_a.trim();
            s.as_raw() as usize
        });
        let t2 = std::thread::spawn(move || {
            let s = ctx_b
                .noise_tile_surface(NoisePattern::FineSand)
                .expect("noise tile thread 2");
            ctx_b.trim();
            s.as_raw() as usize
        });

        let p1 = t1.join().expect("thread 1 panicked");
        let p2 = t2.join().expect("thread 2 panicked");
        assert_ne!(p1, 0);
        assert_eq!(
            p1, p2,
            "same noise pattern should reuse the single shared 512x512 surface"
        );
        assert_eq!(SHARED_NOISE_TILE_DIM, 512);
        ctx.release_cached_surfaces();
        ctx.trim();
    }
}
