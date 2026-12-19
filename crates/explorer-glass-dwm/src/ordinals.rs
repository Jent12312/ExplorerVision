use std::ffi::c_void;

use windows::core::{w, Interface, IUnknown, HRESULT, PCSTR};
use windows::Win32::Foundation::{HWND, RECT, SIZE};
use windows::Win32::Graphics::DirectComposition::{
    IDCompositionDesktopDevice, IDCompositionDevice, IDCompositionVisual2,
};
use windows::Win32::Graphics::Dwm::{DwmUnregisterThumbnail, DWM_THUMBNAIL_PROPERTIES};
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32,
};

pub const E_SEH_FAULT: i32 = 0x8007_03E6u32 as i32;

const ORD_CREATE_SINGLE_THUMBNAIL_VISUAL: usize = 147;
const ORD_CREATE_SHARED_VIRTUAL_DESKTOP_VISUAL: usize = 163;
const ORD_UPDATE_SHARED_VIRTUAL_DESKTOP_VISUAL: usize = 164;

extern "C" {
    fn seh_call_create_shared_visual(
        fn_ptr: *mut c_void,
        hwnd_dest: HWND,
        dcomp_device: *mut c_void,
        out_visual: *mut *mut c_void,
        out_thumb: *mut isize,
    ) -> i32;

    fn seh_call_update_shared_visual_7(
        fn_ptr: *mut c_void,
        thumb: isize,
        include_hwnds: *const HWND,
        include_count: u32,
        exclude_hwnds: *const HWND,
        exclude_count: u32,
        src_rect: *mut RECT,
        dest_size: *mut SIZE,
    ) -> i32;

    fn seh_call_update_shared_visual(
        fn_ptr: *mut c_void,
        thumb: isize,
        include_hwnds: *const HWND,
        include_count: u32,
        exclude_hwnds: *const HWND,
        exclude_count: u32,
        src_rect: *mut RECT,
        dest_size: *mut SIZE,
        flags: u32,
    ) -> i32;

    #[allow(dead_code)]
    fn seh_call_create_single_thumbnail_visual(
        fn_ptr: *mut c_void,
        hwnd_dest: HWND,
        hwnd_src: HWND,
        thumb_flags: u32,
        thumb_props: *const c_void,
        dcomp_device: *mut c_void,
        out_visual: *mut *mut c_void,
        out_thumb: *mut isize,
    ) -> i32;
}

/// Holds resolved private ordinal entrypoints from `System32\dwmapi.dll`.
#[derive(Clone, Copy)]
pub struct DwmSharedVisualApi {
    fn_create_shared: *mut c_void,
    fn_update_shared: *mut c_void,
    #[allow(dead_code)]
    fn_create_single_thumb: *mut c_void,
}

// SAFETY: Exported function pointers inside `dwmapi.dll` are process-global immutable addresses.
unsafe impl Send for DwmSharedVisualApi {}
// SAFETY: Exported function pointers inside `dwmapi.dll` are process-global immutable addresses.
unsafe impl Sync for DwmSharedVisualApi {}

impl DwmSharedVisualApi {
    /// Loads `System32\dwmapi.dll` and resolves ordinals `#163`, `#164`, and `#147`.
    pub fn load() -> Result<Self, String> {
        // SAFETY: Loading system `dwmapi.dll` with `LOAD_LIBRARY_SEARCH_SYSTEM32` and querying ordinal exports.
        unsafe {
            let h_dwm = LoadLibraryExW(w!("dwmapi.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32)
                .map_err(|e| format!("LoadLibraryExW(dwmapi.dll): {e}"))?;

            let p_create = GetProcAddress(
                h_dwm,
                PCSTR(ORD_CREATE_SHARED_VIRTUAL_DESKTOP_VISUAL as *const u8),
            )
            .ok_or_else(|| "dwmapi.dll ordinal #163 missing".to_string())?;

            let p_update = GetProcAddress(
                h_dwm,
                PCSTR(ORD_UPDATE_SHARED_VIRTUAL_DESKTOP_VISUAL as *const u8),
            )
            .ok_or_else(|| "dwmapi.dll ordinal #164 missing".to_string())?;

            let p_single = GetProcAddress(
                h_dwm,
                PCSTR(ORD_CREATE_SINGLE_THUMBNAIL_VISUAL as *const u8),
            )
            .map(|f| f as *mut c_void)
            .unwrap_or(std::ptr::null_mut());

            Ok(Self {
                fn_create_shared: p_create as *mut c_void,
                fn_update_shared: p_update as *mut c_void,
                fn_create_single_thumb: p_single,
            })
        }
    }

    /// Calls ordinal `#163` (`DwmpCreateSharedVirtualDesktopVisual`) inside an MSVC SEH guard.
    pub fn create_shared_visual(
        &self,
        hwnd_dest: HWND,
        dcomp_device: &IDCompositionDesktopDevice,
    ) -> Result<(IDCompositionVisual2, isize), i32> {
        // Try `IDCompositionDesktopDevice*` first, then `IDCompositionDevice*` if DWM rejects it.
        let mut raw_visual: *mut c_void = std::ptr::null_mut();
        let mut thumb: isize = 0;

        // SAFETY: `fn_create_shared` is protected by `__try/__except`; `dcomp_device.as_raw()` is a live COM pointer.
        let mut hr = unsafe {
            seh_call_create_shared_visual(
                self.fn_create_shared,
                hwnd_dest,
                dcomp_device.as_raw(),
                &mut raw_visual,
                &mut thumb,
            )
        };

        if hr < 0 && hr != E_SEH_FAULT {
            if let Ok(dev_base) = dcomp_device.cast::<IDCompositionDevice>() {
                raw_visual = std::ptr::null_mut();
                thumb = 0;
                // SAFETY: Fallback attempt passing `IDCompositionDevice*` interface pointer under SEH guard.
                hr = unsafe {
                    seh_call_create_shared_visual(
                        self.fn_create_shared,
                        hwnd_dest,
                        dev_base.as_raw(),
                        &mut raw_visual,
                        &mut thumb,
                    )
                };
            }
        }

        if hr < 0 {
            if thumb != 0 {
                self.unregister_thumbnail(thumb);
            }
            return Err(hr);
        }
        if raw_visual.is_null() {
            if thumb != 0 {
                self.unregister_thumbnail(thumb);
            }
            return Err(windows::Win32::Foundation::E_POINTER.0);
        }

        // SAFETY: `raw_visual` is a newly returned COM `IDCompositionVisual*` with refcount 1; `from_raw` takes ownership.
        let visual_unk = unsafe { IUnknown::from_raw(raw_visual) };
        match visual_unk.cast::<IDCompositionVisual2>() {
            Ok(v2) => Ok((v2, thumb)),
            Err(e) => {
                if thumb != 0 {
                    self.unregister_thumbnail(thumb);
                }
                Err(e.code().0)
            }
        }
    }

    /// Calls ordinal `#164` (`DwmpUpdateSharedVirtualDesktopVisual` / `MultiWindowVisual`) inside an MSVC SEH guard.
    /// `flags == u32::MAX` selects the 7-argument Win10 pre-20xxx signature without `dwFlags`.
    pub fn update_shared_visual(
        &self,
        thumb: isize,
        include: &[HWND],
        exclude: &[HWND],
        mut src_rect: RECT,
        mut dest_size: SIZE,
        flags: u32,
    ) -> Result<(), i32> {
        let inc_ptr = if include.is_empty() {
            std::ptr::null()
        } else {
            include.as_ptr()
        };
        let exc_ptr = if exclude.is_empty() {
            std::ptr::null()
        } else {
            exclude.as_ptr()
        };

        // SAFETY: All slice/struct pointers remain valid for the synchronous SEH-guarded call.
        let hr = unsafe {
            if flags == u32::MAX {
                seh_call_update_shared_visual_7(
                    self.fn_update_shared,
                    thumb,
                    inc_ptr,
                    include.len() as u32,
                    exc_ptr,
                    exclude.len() as u32,
                    &mut src_rect,
                    &mut dest_size,
                )
            } else {
                seh_call_update_shared_visual(
                    self.fn_update_shared,
                    thumb,
                    inc_ptr,
                    include.len() as u32,
                    exc_ptr,
                    exclude.len() as u32,
                    &mut src_rect,
                    &mut dest_size,
                    flags,
                )
            }
        };
        if hr < 0 {
            Err(hr)
        } else {
            Ok(())
        }
    }

    pub fn unregister_thumbnail(&self, thumb: isize) {
        if thumb != 0 {
            // SAFETY: `thumb` is a valid DWM thumbnail handle returned by `#163` or `#147`.
            unsafe {
                let _ = DwmUnregisterThumbnail(thumb);
            }
        }
    }

    /// Calls ordinal `#147` (`DwmpCreateSharedThumbnailVisual`) inside an MSVC SEH guard.
    pub fn create_single_thumbnail_visual(
        &self,
        hwnd_dest: HWND,
        hwnd_src: HWND,
        thumb_flags: u32,
        props: &DWM_THUMBNAIL_PROPERTIES,
        dcomp_device: &IDCompositionDesktopDevice,
    ) -> Result<(IDCompositionVisual2, isize), i32> {
        let mut raw_visual: *mut c_void = std::ptr::null_mut();
        let mut thumb: isize = 0;

        // SAFETY: `fn_create_single_thumb` is protected by `__try/__except`; `props` and `dcomp_device` are live pointers.
        let mut hr = unsafe {
            seh_call_create_single_thumbnail_visual(
                self.fn_create_single_thumb,
                hwnd_dest,
                hwnd_src,
                thumb_flags,
                props as *const DWM_THUMBNAIL_PROPERTIES as *const c_void,
                dcomp_device.as_raw(),
                &mut raw_visual,
                &mut thumb,
            )
        };

        if hr < 0 && hr != E_SEH_FAULT {
            if let Ok(dev_base) = dcomp_device.cast::<IDCompositionDevice>() {
                raw_visual = std::ptr::null_mut();
                thumb = 0;
                // SAFETY: Fallback attempt passing `IDCompositionDevice*` interface pointer under SEH guard.
                hr = unsafe {
                    seh_call_create_single_thumbnail_visual(
                        self.fn_create_single_thumb,
                        hwnd_dest,
                        hwnd_src,
                        thumb_flags,
                        props as *const DWM_THUMBNAIL_PROPERTIES as *const c_void,
                        dev_base.as_raw(),
                        &mut raw_visual,
                        &mut thumb,
                    )
                };
            }
        }

        if hr < 0 {
            if thumb != 0 {
                self.unregister_thumbnail(thumb);
            }
            return Err(hr);
        }
        if raw_visual.is_null() {
            if thumb != 0 {
                self.unregister_thumbnail(thumb);
            }
            return Err(windows::Win32::Foundation::E_POINTER.0);
        }

        // SAFETY: `raw_visual` is a newly returned COM `IDCompositionVisual*` with refcount 1.
        let visual_unk = unsafe { IUnknown::from_raw(raw_visual) };
        match visual_unk.cast::<IDCompositionVisual2>() {
            Ok(v2) => Ok((v2, thumb)),
            Err(e) => {
                if thumb != 0 {
                    self.unregister_thumbnail(thumb);
                }
                Err(e.code().0)
            }
        }
    }
}

pub fn format_hr(hr: i32) -> String {
    let err = windows::core::Error::from(HRESULT(hr));
    format!("0x{:08X} ({})", hr as u32, err.message())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_seh_guard_catches_null_fn_pointer() {
        let mut out_vis: *mut c_void = std::ptr::null_mut();
        let mut out_thumb: isize = 0;
        // SAFETY: Passing null `fn_ptr` exercises the null-pointer guard in the C SEH trampoline.
        let hr = unsafe {
            seh_call_create_shared_visual(
                std::ptr::null_mut(),
                HWND::default(),
                std::ptr::null_mut(),
                &mut out_vis,
                &mut out_thumb,
            )
        };
        assert_eq!(hr, windows::Win32::Foundation::E_POINTER.0);
    }
}
