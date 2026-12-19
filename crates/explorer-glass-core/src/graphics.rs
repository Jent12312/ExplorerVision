use std::cell::RefCell;
use std::fmt;

use windows::core::{Interface, Result as WinResult};
use windows::Win32::Foundation::{POINT, RECT};
use windows::Foundation::Numerics::Matrix3x2;
use windows::Win32::Graphics::Direct2D::Common::{D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_PIXEL_FORMAT};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1Bitmap1, ID2D1Device, ID2D1DeviceContext, ID2D1Factory1,
    D2D1_BITMAP_OPTIONS_CANNOT_DRAW, D2D1_BITMAP_OPTIONS_TARGET, D2D1_BITMAP_PROPERTIES1,
    D2D1_DEVICE_CONTEXT_OPTIONS_NONE, D2D1_FACTORY_OPTIONS, D2D1_FACTORY_TYPE_SINGLE_THREADED,
};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL_10_0, D3D_FEATURE_LEVEL_10_1,
    D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION,
};
use windows::Win32::Graphics::DirectComposition::{
    DCompositionCreateDevice3, IDCompositionDesktopDevice, IDCompositionDevice3,
    IDCompositionSurface,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Dxgi::{
    IDXGIDevice, IDXGISurface, DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET,
};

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

/// Shared D3D11 + D2D1 + DirectComposition (`IDCompositionDesktopDevice` / `IDCompositionDevice3`) context.
pub struct GlassGraphicsContext {
    _d3d_device: ID3D11Device,
    d2d_device: ID2D1Device,
    d2d_context: ID2D1DeviceContext,
    desktop_device: IDCompositionDesktopDevice,
    device3: IDCompositionDevice3,
    wallpaper_cache: RefCell<Option<crate::wallpaper::CachedWallpaper>>,
}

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
        let dxgi_device: IDXGIDevice = d3d_device.cast()?;

        // SAFETY: Creating D2D1 factory, device, and device context bound to `dxgi_device`.
        let (d2d_device, d2d_context) = unsafe {
            let factory: ID2D1Factory1 = D2D1CreateFactory(
                D2D1_FACTORY_TYPE_SINGLE_THREADED,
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
            _d3d_device: d3d_device,
            d2d_device,
            d2d_context,
            desktop_device,
            device3,
            wallpaper_cache: RefCell::new(None),
        })
    }

    pub fn wallpaper_surface(
        &self,
        virtual_rect: RECT,
        force_refresh: bool,
    ) -> Result<crate::wallpaper::CachedWallpaper, GlassError> {
        if !force_refresh {
            if let Some(cached) = self.wallpaper_cache.borrow().as_ref() {
                if cached.virtual_rect == virtual_rect {
                    return Ok(cached.clone());
                }
            }
        }
        let built = crate::wallpaper::build_wallpaper_surface(self, virtual_rect)?;
        *self.wallpaper_cache.borrow_mut() = Some(built.clone());
        Ok(built)
    }

    pub fn invalidate_wallpaper(&self) {
        self.wallpaper_cache.borrow_mut().take();
    }

    pub fn d2d_device(&self) -> &ID2D1Device {
        &self.d2d_device
    }

    pub fn d2d_context(&self) -> &ID2D1DeviceContext {
        &self.d2d_context
    }

    pub fn desktop_device(&self) -> &IDCompositionDesktopDevice {
        &self.desktop_device
    }

    pub fn device3(&self) -> &IDCompositionDevice3 {
        &self.device3
    }

    pub fn commit(&self) -> Result<(), GlassError> {
        // SAFETY: `desktop_device` is a valid live COM DirectComposition device.
        unsafe { self.desktop_device.Commit()? };
        Ok(())
    }

    /// Draws into an `IDCompositionSurface` using a D2D1DeviceContext with guaranteed `EndDraw` on drop
    /// and exact `offset` translation for DirectComposition surface atlas coordinates.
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

        let mut offset = POINT::default();
        // SAFETY: `BeginDraw` returns the backing `IDXGISurface` and atlas offset; `SurfaceEndGuard` ensures `EndDraw`.
        let dxgi_surface: IDXGISurface = unsafe { surface.BeginDraw(None, &mut offset)? };
        let _guard = SurfaceEndGuard {
            surface,
            dc: &self.d2d_context,
        };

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
            let target_bmp: ID2D1Bitmap1 = self
                .d2d_context
                .CreateBitmapFromDxgiSurface(&dxgi_surface, Some(&props))?;
            self.d2d_context.SetTarget(&target_bmp);
            self.d2d_context.BeginDraw();
            let translation = Matrix3x2::translation(offset.x as f32, offset.y as f32);
            self.d2d_context.SetTransform(&translation);
            let inner_res = draw_fn(&self.d2d_context);
            let end_res = self.d2d_context.EndDraw(None, None);
            inner_res?;
            end_res?;
        }

        Ok(())
    }
}
