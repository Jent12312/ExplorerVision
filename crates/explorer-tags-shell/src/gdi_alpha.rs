use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::ffi::c_void;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

use minhook::MinHook;
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{BOOL, POINT, RECT, SIZE};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, ETO_OPAQUE, FillRect,
    GdiAlphaBlend, GetBkColor, GetCurrentObject, GetDCBrushColor, GetLayout, GetObjectW,
    GetStockObject, GetSysColor, GetTextAlign, GetTextColor, PatBlt, SelectObject, SetBkColor,
    SetBkMode, SetLayout, SetTextAlign, SetTextColor, AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, BLACKNESS, BLENDFUNCTION, COLOR_HIGHLIGHT, DC_BRUSH, DC_LAYOUT,
    DIB_RGB_COLORS, DRAW_TEXT_FORMAT, ETO_GLYPH_INDEX, ETO_OPTIONS, HBITMAP, HBRUSH, HDC, HGDIOBJ,
    LOGBRUSH, OBJ_BRUSH, OBJ_FONT, PATCOPY, ROP_CODE, SYS_COLOR_INDEX, TA_BASELINE, TA_BOTTOM,
    TA_CENTER, TA_RIGHT, TRANSPARENT, TRIVERTEX, WHITENESS,
};
use windows::Win32::UI::Controls::{
    BeginBufferedPaint, EndBufferedPaint, BPBF_TOPDOWNDIB, BPPF_ERASE, BP_BUFFERFORMAT,
    BP_PAINTPARAMS, DTTOPTS, DTTOPTS_FLAGS, DTT_COMPOSITED, HTHEME,
};

use crate::iat_hook::{install_iat_hook, restore_iat_hook, IatPatch};
use crate::safety::{guard_hook, is_glass_disabled};

type FnDrawThemeText = unsafe extern "system" fn(
    HTHEME,
    HDC,
    i32,
    i32,
    PCWSTR,
    i32,
    u32,
    u32,
    *const RECT,
) -> windows::core::HRESULT;

type FnDrawThemeTextEx = unsafe extern "system" fn(
    HTHEME,
    HDC,
    i32,
    i32,
    PCWSTR,
    i32,
    u32,
    *mut RECT,
    *const DTTOPTS,
) -> windows::core::HRESULT;

type FnExtTextOutW = unsafe extern "system" fn(
    HDC,
    i32,
    i32,
    ETO_OPTIONS,
    *const RECT,
    PCWSTR,
    u32,
    *const i32,
) -> BOOL;

type FnDrawTextW =
    unsafe extern "system" fn(HDC, PWSTR, i32, *mut RECT, DRAW_TEXT_FORMAT) -> i32;

type FnFillRect = unsafe extern "system" fn(HDC, *const RECT, HBRUSH) -> i32;

type FnBeginBufferedPaint = unsafe extern "system" fn(
    HDC,
    *const RECT,
    BP_BUFFERFORMAT,
    *const BP_PAINTPARAMS,
    *mut HDC,
) -> isize;

static ORIG_DRAW_THEME_TEXT: AtomicUsize = AtomicUsize::new(0);
static ORIG_DRAW_THEME_TEXT_EX: AtomicUsize = AtomicUsize::new(0);
static ORIG_BEGIN_BUFFERED_PAINT: AtomicUsize = AtomicUsize::new(0);
static ORIG_EXT_TEXT_OUT_W: AtomicUsize = AtomicUsize::new(0);
static ORIG_DRAW_TEXT_W: AtomicUsize = AtomicUsize::new(0);
static ORIG_FILL_RECT: AtomicUsize = AtomicUsize::new(0);
static ORIG_GDIP_FILL_RECT: AtomicUsize = AtomicUsize::new(0);
static ORIG_UIRIBBON_PAT_BLT: AtomicUsize = AtomicUsize::new(0);
static ORIG_OVERFLOW_PAT_BLT: AtomicUsize = AtomicUsize::new(0);
static ORIG_UIRIBBON_GRADIENT_FILL: AtomicUsize = AtomicUsize::new(0);

type FnGdipFillRectangle =
    unsafe extern "system" fn(*mut c_void, *mut c_void, f32, f32, f32, f32) -> i32;
type FnGdipGetBrushType = unsafe extern "system" fn(*mut c_void, *mut i32) -> i32;
type FnGdipGetSolidFillColor = unsafe extern "system" fn(*mut c_void, *mut u32) -> i32;
type FnGdipGetLineColors = unsafe extern "system" fn(*mut c_void, *mut u32) -> i32;
type FnGdipCreateSolidFill = unsafe extern "system" fn(u32, *mut *mut c_void) -> i32;
type FnGdipDeleteBrush = unsafe extern "system" fn(*mut c_void) -> i32;
type FnGdipGetCompositingMode = unsafe extern "system" fn(*mut c_void, *mut i32) -> i32;
type FnGdipSetCompositingMode = unsafe extern "system" fn(*mut c_void, i32) -> i32;
type FnPatBlt = unsafe extern "system" fn(HDC, i32, i32, i32, i32, ROP_CODE) -> BOOL;
type FnGdiGradientFill =
    unsafe extern "system" fn(HDC, *const TRIVERTEX, u32, *const c_void, u32, u32) -> BOOL;

static FN_GDIP_GET_BRUSH_TYPE: AtomicUsize = AtomicUsize::new(0);
static FN_GDIP_GET_SOLID_COLOR: AtomicUsize = AtomicUsize::new(0);
static FN_GDIP_GET_LINE_COLORS: AtomicUsize = AtomicUsize::new(0);
static FN_GDIP_CREATE_SOLID_FILL: AtomicUsize = AtomicUsize::new(0);
static FN_GDIP_DELETE_BRUSH: AtomicUsize = AtomicUsize::new(0);
static FN_GDIP_GET_COMP_MODE: AtomicUsize = AtomicUsize::new(0);
static FN_GDIP_SET_COMP_MODE: AtomicUsize = AtomicUsize::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GdipRibbonAction {
    PassThrough,
    ClearTransparent,
    ReplaceWithArgb(u32),
}

pub fn classify_gdip_ribbon_fill(argb: u32, w: f32, h: f32, is_dark: bool) -> GdipRibbonAction {
    let a = ((argb >> 24) & 0xFF) as u8;
    if a < 180 || (w <= 16.0 && h <= 16.0) {
        return GdipRibbonAction::PassThrough;
    }
    let r = ((argb >> 16) & 0xFF) as u8;
    let g = ((argb >> 8) & 0xFF) as u8;
    let b = (argb & 0xFF) as u8;
    let spread = r.max(g).max(b).saturating_sub(r.min(g).min(b));

    // Thin separator lines -> delicate translucent divider
    if w <= 2.5 || h <= 2.5 {
        let div = if is_dark { 0x22FF_FFFF } else { 0x2200_0000 };
        return GdipRibbonAction::ReplaceWithArgb(div);
    }

    // Colored fills (File magenta, Manage green, Search tools peach, etc.) -> airy frosted tint
    if spread > 24 {
        let tint_alpha = 0x24u32;
        return GdipRibbonAction::ReplaceWithArgb((tint_alpha << 24) | (argb & 0x00FF_FFFF));
    }

    // Large neutral Ribbon panels -> clear completely to glass
    if w >= 140.0 || h >= 36.0 {
        return GdipRibbonAction::ClearTransparent;
    }

    // Medium neutral boxes (tabs / buttons)
    let lum = (r as u16 + g as u16 + b as u16) / 3;
    let is_bg_neutral = if is_dark { lum <= 58 } else { lum >= 215 };
    if is_bg_neutral {
        GdipRibbonAction::ClearTransparent
    } else {
        let hover = if is_dark { 0x20FF_FFFF } else { 0x1800_0000 };
        GdipRibbonAction::ReplaceWithArgb(hover)
    }
}

static IAT_PATCHES: OnceLock<Mutex<Vec<IatPatch>>> = OnceLock::new();
static PATCHED_MODULES: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();

const PERSISTENT_MAX_W: i32 = 1024;
const PERSISTENT_MAX_H: i32 = 128;

thread_local! {
    static IN_ALPHA_REPAIR: Cell<bool> = const { Cell::new(false) };
    static DUAL_SURFACE: RefCell<Option<DualPassSurface>> = const { RefCell::new(None) };
}

pub fn release_thread_scratch() {
    DUAL_SURFACE.with(|cell| {
        if let Ok(mut b) = cell.try_borrow_mut() {
            *b = None;
        }
    });
}

struct ReentrancyGuard;
impl Drop for ReentrancyGuard {
    fn drop(&mut self) {
        IN_ALPHA_REPAIR.with(|f| f.set(false));
    }
}

struct DualPassSurface {
    width: i32,
    height: i32,
    black_dc: HDC,
    black_bmp: HBITMAP,
    black_old: HGDIOBJ,
    black_bits: *mut u8,
    white_dc: HDC,
    white_bmp: HBITMAP,
    white_old: HGDIOBJ,
    white_bits: *mut u8,
}

impl DualPassSurface {
    unsafe fn create(width: i32, height: i32) -> Option<Self> {
        let w = width.clamp(64, 4096);
        let h = height.clamp(32, 2048);

        let black_dc = CreateCompatibleDC(HDC::default());
        let white_dc = CreateCompatibleDC(HDC::default());
        if black_dc.is_invalid() || white_dc.is_invalid() {
            if !black_dc.is_invalid() {
                let _ = DeleteDC(black_dc);
            }
            if !white_dc.is_invalid() {
                let _ = DeleteDC(white_dc);
            }
            return None;
        }

        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h, // top-down DIB
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };

        let mut black_ptr: *mut c_void = std::ptr::null_mut();
        let mut white_ptr: *mut c_void = std::ptr::null_mut();
        let Ok(black_bmp) =
            CreateDIBSection(black_dc, &bmi, DIB_RGB_COLORS, &mut black_ptr, None, 0)
        else {
            let _ = DeleteDC(black_dc);
            let _ = DeleteDC(white_dc);
            return None;
        };
        let Ok(white_bmp) =
            CreateDIBSection(white_dc, &bmi, DIB_RGB_COLORS, &mut white_ptr, None, 0)
        else {
            let _ = DeleteObject(black_bmp);
            let _ = DeleteDC(black_dc);
            let _ = DeleteDC(white_dc);
            return None;
        };

        if black_ptr.is_null() || white_ptr.is_null() {
            let _ = DeleteObject(black_bmp);
            let _ = DeleteObject(white_bmp);
            let _ = DeleteDC(black_dc);
            let _ = DeleteDC(white_dc);
            return None;
        }

        let black_old = SelectObject(black_dc, black_bmp);
        let white_old = SelectObject(white_dc, white_bmp);

        Some(Self {
            width: w,
            height: h,
            black_dc,
            black_bmp,
            black_old,
            black_bits: black_ptr as *mut u8,
            white_dc,
            white_bmp,
            white_old,
            white_bits: white_ptr as *mut u8,
        })
    }

    unsafe fn ensure_size(&mut self, req_w: i32, req_h: i32) -> bool {
        if req_w <= self.width && req_h <= self.height {
            return true;
        }
        let next_w = req_w.max(self.width).clamp(64, PERSISTENT_MAX_W);
        let next_h = req_h.max(self.height).clamp(32, PERSISTENT_MAX_H);
        if let Some(new_surf) = Self::create(next_w, next_h) {
            *self = new_surf;
            true
        } else {
            false
        }
    }
}

impl Drop for DualPassSurface {
    fn drop(&mut self) {
        unsafe {
            if !self.black_dc.is_invalid() {
                if !self.black_old.is_invalid() {
                    SelectObject(self.black_dc, self.black_old);
                }
                if !self.black_bmp.is_invalid() {
                    let _ = DeleteObject(self.black_bmp);
                }
                let _ = DeleteDC(self.black_dc);
            }
            if !self.white_dc.is_invalid() {
                if !self.white_old.is_invalid() {
                    SelectObject(self.white_dc, self.white_old);
                }
                if !self.white_bmp.is_invalid() {
                    let _ = DeleteObject(self.white_bmp);
                }
                let _ = DeleteDC(self.white_dc);
            }
        }
    }
}

extern "C" {
    fn et_extract_dual_pass_bgra_sse2(
        black_bgra: *mut u8,
        white_bgra: *const u8,
        byte_len: usize,
    );
}

/// Converts dual-pass black/white BGRA pixels into premultiplied BGRA in-place in `black_bgra`
/// using the pure-C SSE2 kernel in `gdi_alpha_fast.c`.
pub fn extract_dual_pass_premultiplied_bgra_in_place(black_bgra: &mut [u8], white_bgra: &[u8]) {
    let len = black_bgra.len().min(white_bgra.len());
    if len < 4 {
        return;
    }
    // SAFETY: `len` is bounded by both slices' lengths, and the C SSE2 kernel reads/writes strictly within `len & !3`.
    unsafe {
        et_extract_dual_pass_bgra_sse2(black_bgra.as_mut_ptr(), white_bgra.as_ptr(), len);
    }
}

#[cfg(test)]
fn extract_dual_pass_premultiplied_bgra_scalar(black_bgra: &mut [u8], white_bgra: &[u8]) {
    let len = black_bgra.len().min(white_bgra.len());
    let mut i = 0;
    while i + 4 <= len {
        let bb = black_bgra[i] as i32;
        let bg = black_bgra[i + 1] as i32;
        let br = black_bgra[i + 2] as i32;

        let wb = white_bgra[i] as i32;
        let wg = white_bgra[i + 1] as i32;
        let wr = white_bgra[i + 2] as i32;

        let ab = (255 - (wb - bb)).clamp(0, 255);
        let ag = (255 - (wg - bg)).clamp(0, 255);
        let ar = (255 - (wr - br)).clamp(0, 255);

        let alpha = ((ab + ag + ar + 1) / 3).clamp(0, 255);
        if alpha == 0 {
            black_bgra[i] = 0;
            black_bgra[i + 1] = 0;
            black_bgra[i + 2] = 0;
            black_bgra[i + 3] = 0;
        } else {
            black_bgra[i] = bb.clamp(0, alpha) as u8;
            black_bgra[i + 1] = bg.clamp(0, alpha) as u8;
            black_bgra[i + 2] = br.clamp(0, alpha) as u8;
            black_bgra[i + 3] = alpha as u8;
        }
        i += 4;
    }
}

unsafe fn should_repair_dc(hdc: HDC) -> bool {
    if is_glass_disabled() || hdc.is_invalid() {
        return false;
    }
    crate::explorer_glass::is_dc_under_active_glass(hdc)
}

unsafe fn resolve_uxtheme_proc(name: &str) -> Option<usize> {
    let hmod = windows::Win32::System::LibraryLoader::GetModuleHandleW(windows::core::w!(
        "uxtheme.dll"
    ))
    .ok()?;
    let cname = std::ffi::CString::new(name).ok()?;
    let proc = windows::Win32::System::LibraryLoader::GetProcAddress(
        hmod,
        windows::core::PCSTR(cname.as_ptr() as *const u8),
    )?;
    Some(proc as usize)
}

unsafe fn call_orig_draw_theme_text(
    htheme: HTHEME,
    hdc: HDC,
    part_id: i32,
    state_id: i32,
    text: PCWSTR,
    char_count: i32,
    flags: u32,
    flags2: u32,
    rect: *const RECT,
) -> windows::core::HRESULT {
    let addr = ORIG_DRAW_THEME_TEXT.load(Ordering::Acquire);
    if addr == 0 {
        return windows::core::HRESULT(0);
    }
    let f: FnDrawThemeText = std::mem::transmute(addr);
    f(
        htheme, hdc, part_id, state_id, text, char_count, flags, flags2, rect,
    )
}

unsafe fn call_orig_draw_theme_text_ex(
    htheme: HTHEME,
    hdc: HDC,
    part_id: i32,
    state_id: i32,
    text: PCWSTR,
    char_count: i32,
    flags: u32,
    rect: *mut RECT,
    opts: *const DTTOPTS,
) -> windows::core::HRESULT {
    let addr = ORIG_DRAW_THEME_TEXT_EX.load(Ordering::Acquire);
    if addr == 0 {
        return windows::core::HRESULT(0);
    }
    let f: FnDrawThemeTextEx = std::mem::transmute(addr);
    f(
        htheme, hdc, part_id, state_id, text, char_count, flags, rect, opts,
    )
}

const DT_CALCRECT_FLAG: u32 = 0x0000_0400;

unsafe fn call_orig_begin_buffered_paint(
    hdc_target: HDC,
    prc_target: *const RECT,
    dw_format: BP_BUFFERFORMAT,
    p_paint_params: *const BP_PAINTPARAMS,
    phdc: *mut HDC,
) -> isize {
    let addr = ORIG_BEGIN_BUFFERED_PAINT.load(Ordering::Acquire);
    if addr == 0 {
        return BeginBufferedPaint(
            hdc_target,
            prc_target,
            dw_format,
            (!p_paint_params.is_null()).then_some(p_paint_params),
            phdc,
        );
    }
    let f: FnBeginBufferedPaint = std::mem::transmute(addr);
    f(hdc_target, prc_target, dw_format, p_paint_params, phdc)
}

unsafe extern "system" fn begin_buffered_paint_hook(
    hdc_target: HDC,
    prc_target: *const RECT,
    dw_format: BP_BUFFERFORMAT,
    p_paint_params: *const BP_PAINTPARAMS,
    phdc: *mut HDC,
) -> isize {
    guard_hook(
        "BeginBufferedPaint",
        || {
            if !IN_ALPHA_REPAIR.with(|f| f.get()) && should_repair_dc(hdc_target) {
                let mut local_params = if !p_paint_params.is_null() {
                    *p_paint_params
                } else {
                    BP_PAINTPARAMS {
                        cbSize: std::mem::size_of::<BP_PAINTPARAMS>() as u32,
                        ..Default::default()
                    }
                };
                local_params.dwFlags |= BPPF_ERASE;
                return call_orig_begin_buffered_paint(
                    hdc_target,
                    prc_target,
                    dw_format,
                    &local_params,
                    phdc,
                );
            }
            call_orig_begin_buffered_paint(hdc_target, prc_target, dw_format, p_paint_params, phdc)
        },
        || call_orig_begin_buffered_paint(hdc_target, prc_target, dw_format, p_paint_params, phdc),
    )
}

unsafe extern "system" fn draw_theme_text_hook(
    htheme: HTHEME,
    hdc: HDC,
    part_id: i32,
    state_id: i32,
    text: PCWSTR,
    char_count: i32,
    flags: u32,
    flags2: u32,
    rect: *const RECT,
) -> windows::core::HRESULT {
    guard_hook(
        "DrawThemeText",
        || {
            if !rect.is_null()
                && (flags & DT_CALCRECT_FLAG) == 0
                && should_repair_dc(hdc)
                && !IN_ALPHA_REPAIR.with(|f| f.get())
            {
                let mut rc = *rect;
                let opts = DTTOPTS {
                    dwSize: std::mem::size_of::<DTTOPTS>() as u32,
                    dwFlags: DTT_COMPOSITED,
                    ..Default::default()
                };
                if let Some(hr) = draw_theme_text_ex_buffered(
                    htheme, hdc, part_id, state_id, text, char_count, flags, &mut rc, &opts,
                ) {
                    return hr;
                }
            }
            call_orig_draw_theme_text(
                htheme, hdc, part_id, state_id, text, char_count, flags, flags2, rect,
            )
        },
        || {
            call_orig_draw_theme_text(
                htheme, hdc, part_id, state_id, text, char_count, flags, flags2, rect,
            )
        },
    )
}

unsafe fn draw_theme_text_ex_buffered(
    htheme: HTHEME,
    hdc: HDC,
    part_id: i32,
    state_id: i32,
    text: PCWSTR,
    char_count: i32,
    flags: u32,
    rect: *mut RECT,
    opts: *const DTTOPTS,
) -> Option<windows::core::HRESULT> {
    if rect.is_null()
        || (flags & DT_CALCRECT_FLAG) != 0
        || ORIG_DRAW_THEME_TEXT_EX.load(Ordering::Acquire) == 0
    {
        return None;
    }
    let rc_val = *rect;
    if rc_val.right <= rc_val.left || rc_val.bottom <= rc_val.top {
        return None;
    }
    let mut local_opts = if !opts.is_null() {
        *opts
    } else {
        DTTOPTS {
            dwSize: std::mem::size_of::<DTTOPTS>() as u32,
            ..Default::default()
        }
    };
    if (local_opts.dwFlags & DTT_COMPOSITED) != DTTOPTS_FLAGS(0) {
        return None;
    }
    local_opts.dwFlags |= DTT_COMPOSITED;

    let blend = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: 255,
        AlphaFormat: AC_SRC_ALPHA as u8,
    };
    let params = BP_PAINTPARAMS {
        cbSize: std::mem::size_of::<BP_PAINTPARAMS>() as u32,
        dwFlags: BPPF_ERASE,
        prcExclude: std::ptr::null(),
        pBlendFunction: &blend,
    };
    let mut bp_hdc = HDC::default();
    let hbp = call_orig_begin_buffered_paint(hdc, rect, BPBF_TOPDOWNDIB, &params, &mut bp_hdc);
    if hbp == 0 || bp_hdc.is_invalid() {
        return None;
    }

    IN_ALPHA_REPAIR.with(|f| f.set(true));
    let _guard = ReentrancyGuard;
    let hr = call_orig_draw_theme_text_ex(
        htheme,
        bp_hdc,
        part_id,
        state_id,
        text,
        char_count,
        flags,
        rect,
        &local_opts,
    );
    let _ = EndBufferedPaint(hbp, true);
    Some(hr)
}

unsafe extern "system" fn draw_theme_text_ex_hook(
    htheme: HTHEME,
    hdc: HDC,
    part_id: i32,
    state_id: i32,
    text: PCWSTR,
    char_count: i32,
    flags: u32,
    rect: *mut RECT,
    opts: *const DTTOPTS,
) -> windows::core::HRESULT {
    guard_hook(
        "DrawThemeTextEx",
        || {
            if !rect.is_null()
                && (flags & DT_CALCRECT_FLAG) == 0
                && should_repair_dc(hdc)
                && !IN_ALPHA_REPAIR.with(|f| f.get())
            {
                if let Some(hr) = draw_theme_text_ex_buffered(
                    htheme, hdc, part_id, state_id, text, char_count, flags, rect, opts,
                ) {
                    return hr;
                }
            }
            call_orig_draw_theme_text_ex(
                htheme, hdc, part_id, state_id, text, char_count, flags, rect, opts,
            )
        },
        || {
            call_orig_draw_theme_text_ex(
                htheme, hdc, part_id, state_id, text, char_count, flags, rect, opts,
            )
        },
    )
}

unsafe fn copy_dc_text_state(src: HDC, dst: HDC) -> HGDIOBJ {
    let font = GetCurrentObject(src, OBJ_FONT);
    let old_font = if !font.is_invalid() {
        SelectObject(dst, font)
    } else {
        HGDIOBJ::default()
    };
    SetTextColor(dst, GetTextColor(src));
    SetBkColor(dst, GetBkColor(src));
    SetBkMode(dst, TRANSPARENT);
    SetTextAlign(dst, GetTextAlign(src));
    let layout = GetLayout(src);
    if layout != u32::MAX {
        SetLayout(dst, DC_LAYOUT(layout));
    }
    old_font
}

unsafe fn run_dual_pass_with_surface(
    surf: &mut DualPassSurface,
    hdc: HDC,
    rc: RECT,
    w: i32,
    h: i32,
    mut draw_fn: impl FnMut(HDC, &mut RECT),
) -> bool {
    let _ = PatBlt(surf.black_dc, 0, 0, w, h, BLACKNESS);
    let _ = PatBlt(surf.white_dc, 0, 0, w, h, WHITENESS);

    let old_b = copy_dc_text_state(hdc, surf.black_dc);
    let old_w = copy_dc_text_state(hdc, surf.white_dc);

    let mut local_rc_b = RECT {
        left: 0,
        top: 0,
        right: w,
        bottom: h,
    };
    let mut local_rc_w = local_rc_b;

    draw_fn(surf.black_dc, &mut local_rc_b);
    draw_fn(surf.white_dc, &mut local_rc_w);

    if !old_b.is_invalid() {
        SelectObject(surf.black_dc, old_b);
    }
    if !old_w.is_invalid() {
        SelectObject(surf.white_dc, old_w);
    }

    let stride = surf.width as usize * 4;
    for row in 0..(h as usize) {
        let offset = row * stride;
        let row_bytes = w as usize * 4;
        let b_slice = std::slice::from_raw_parts_mut(surf.black_bits.add(offset), row_bytes);
        let w_slice = std::slice::from_raw_parts(surf.white_bits.add(offset), row_bytes);
        extract_dual_pass_premultiplied_bgra_in_place(b_slice, w_slice);
    }

    let blend = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: 255,
        AlphaFormat: AC_SRC_ALPHA as u8,
    };
    let _ = GdiAlphaBlend(hdc, rc.left, rc.top, w, h, surf.black_dc, 0, 0, w, h, blend);
    true
}

unsafe fn dual_pass_render_rect(
    hdc: HDC,
    rc: RECT,
    draw_fn: impl FnMut(HDC, &mut RECT),
) -> bool {
    let w = rc.right - rc.left;
    let h = rc.bottom - rc.top;
    if w <= 0 || h <= 0 || w > 4096 || h > 2048 {
        return false;
    }

    if w > PERSISTENT_MAX_W || h > PERSISTENT_MAX_H {
        let Some(mut temp) = DualPassSurface::create(w, h) else {
            return false;
        };
        return run_dual_pass_with_surface(&mut temp, hdc, rc, w, h, draw_fn);
    }

    DUAL_SURFACE.with(|cell| {
        let mut borrow = cell.borrow_mut();
        if borrow.is_none() {
            *borrow = DualPassSurface::create(
                w.clamp(64, PERSISTENT_MAX_W),
                h.clamp(32, PERSISTENT_MAX_H),
            );
        }
        let Some(surf) = borrow.as_mut() else {
            return false;
        };
        if !surf.ensure_size(w, h) {
            return false;
        }
        run_dual_pass_with_surface(surf, hdc, rc, w, h, draw_fn)
    })
}

unsafe fn call_orig_ext_text_out_w(
    hdc: HDC,
    x: i32,
    y: i32,
    options: ETO_OPTIONS,
    lprect: *const RECT,
    lpstring: PCWSTR,
    c: u32,
    lp_dx: *const i32,
) -> BOOL {
    let addr = ORIG_EXT_TEXT_OUT_W.load(Ordering::Acquire);
    if addr == 0 {
        return windows::Win32::Graphics::Gdi::ExtTextOutW(
            hdc,
            x,
            y,
            options,
            (!lprect.is_null()).then_some(lprect),
            lpstring,
            c,
            (!lp_dx.is_null()).then_some(lp_dx),
        );
    }
    let f: FnExtTextOutW = std::mem::transmute(addr);
    f(hdc, x, y, options, lprect, lpstring, c, lp_dx)
}

unsafe fn call_orig_fill_rect(hdc: HDC, lprc: *const RECT, hbr: HBRUSH) -> i32 {
    let addr = ORIG_FILL_RECT.load(Ordering::Acquire);
    if addr == 0 {
        if lprc.is_null() {
            return 0;
        }
        return FillRect(hdc, lprc, hbr);
    }
    let f: FnFillRect = std::mem::transmute(addr);
    f(hdc, lprc, hbr)
}

unsafe fn resolve_brush_rgb(hdc: HDC, hbr: HBRUSH) -> Option<(u8, u8, u8)> {
    let raw = hbr.0 as usize;
    if raw == 0 {
        return None;
    }
    if raw <= 32 {
        let col = GetSysColor(SYS_COLOR_INDEX((raw - 1) as i32));
        let r = (col & 0xFF) as u8;
        let g = ((col >> 8) & 0xFF) as u8;
        let b = ((col >> 16) & 0xFF) as u8;
        return Some((r, g, b));
    }
    if hbr.0 == GetStockObject(DC_BRUSH).0 {
        let col = GetDCBrushColor(hdc).0;
        let r = (col & 0xFF) as u8;
        let g = ((col >> 8) & 0xFF) as u8;
        let b = ((col >> 16) & 0xFF) as u8;
        return Some((r, g, b));
    }
    let mut lb = LOGBRUSH::default();
    if GetObjectW(
        HGDIOBJ(hbr.0),
        std::mem::size_of::<LOGBRUSH>() as i32,
        Some(&mut lb as *mut LOGBRUSH as *mut c_void),
    ) > 0
    {
        let col = lb.lbColor.0;
        let r = (col & 0xFF) as u8;
        let g = ((col >> 8) & 0xFF) as u8;
        let b = ((col >> 16) & 0xFF) as u8;
        return Some((r, g, b));
    }
    None
}

unsafe fn blend_solid_1x1(hdc: HDC, rc: RECT, r: u8, g: u8, b: u8, alpha: u8) -> bool {
    let w = rc.right - rc.left;
    let h = rc.bottom - rc.top;
    if w <= 0 || h <= 0 || alpha == 0 {
        return false;
    }
    let pa = alpha as u32;
    DUAL_SURFACE.with(|cell| {
        let mut borrow = cell.borrow_mut();
        if borrow.is_none() {
            *borrow = DualPassSurface::create(64, 32);
        }
        if let Some(surf) = borrow.as_mut() {
            let px = std::slice::from_raw_parts_mut(surf.black_bits, 4);
            px[0] = ((b as u32 * pa + 127) / 255) as u8;
            px[1] = ((g as u32 * pa + 127) / 255) as u8;
            px[2] = ((r as u32 * pa + 127) / 255) as u8;
            px[3] = alpha;
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            let _ = GdiAlphaBlend(hdc, rc.left, rc.top, w, h, surf.black_dc, 0, 0, 1, 1, blend);
            return true;
        }
        false
    })
}

unsafe extern "system" fn fill_rect_hook(hdc: HDC, lprc: *const RECT, hbr: HBRUSH) -> i32 {
    guard_hook(
        "FillRect",
        || {
            let is_overflow = crate::tray_overflow_glass::is_dc_or_thread_under_active_overflow(hdc);
            if lprc.is_null()
                || IN_ALPHA_REPAIR.with(|f| f.get())
                || (!is_overflow && !should_repair_dc(hdc))
            {
                return call_orig_fill_rect(hdc, lprc, hbr);
            }
            let rc = *lprc;
            let w = rc.right - rc.left;
            let h = rc.bottom - rc.top;
            if w <= 0 || h <= 0 {
                return 1;
            }
            if is_overflow {
                crate::tray_overflow_glass::record_overflow_fillrect();
                if let Some((r, g, b)) = resolve_brush_rgb(hdc, hbr) {
                    let spread = r.max(g).max(b).saturating_sub(r.min(g).min(b));
                    if spread > 16 {
                        let _ = PatBlt(hdc, rc.left, rc.top, w, h, BLACKNESS);
                        if blend_solid_1x1(hdc, rc, r, g, b, 64) {
                            return 1;
                        }
                    }
                }
                let _ = PatBlt(hdc, rc.left, rc.top, w, h, BLACKNESS);
                return 1;
            }
            if crate::glass_diag::is_diag_active() {
                let rgb = resolve_brush_rgb(hdc, hbr)
                    .map(|(r, g, b)| ((r as u32) << 16) | ((g as u32) << 8) | (b as u32))
                    .unwrap_or(0xFF_FFFF);
                let hwnd_cls = crate::glass_diag::dc_hwnd_class(hdc);
                crate::glass_diag::record_gdi_fill("FillRect", &hwnd_cls, w, h, rgb, true);
            }
            if let Some((r, g, b)) = resolve_brush_rgb(hdc, hbr) {
                let spread = r.max(g).max(b).saturating_sub(r.min(g).min(b));
                if rc.left < 100
                    && rc.top < 40
                    && (36..=100).contains(&w)
                    && (16..=38).contains(&h)
                    && spread > 25
                {
                    let hwnd_cls = crate::glass_diag::dc_hwnd_class(hdc);
                    if hwnd_cls == "<null>"
                        || hwnd_cls == "NetUIHWND"
                        || hwnd_cls.starts_with("UIRibbon")
                    {
                        let _ = PatBlt(hdc, rc.left, rc.top, w, h, BLACKNESS);
                        let is_dark = explorer_tags_core::detect_system_theme("auto").is_dark;
                        crate::panel_glass::draw_file_tab_glass(hdc, rc, false, false, is_dark);
                        return 1;
                    }
                }
                if w <= 2 || h <= 2 {
                    let alpha = if spread > 16 { 180 } else { 40 };
                    let _ = PatBlt(hdc, rc.left, rc.top, w, h, BLACKNESS);
                    if blend_solid_1x1(hdc, rc, r, g, b, alpha) {
                        return 1;
                    }
                } else if spread > 16 {
                    // Colored selection/marquee/highlight fill -> frosted translucent glass instead of wiping!
                    let _ = PatBlt(hdc, rc.left, rc.top, w, h, BLACKNESS);
                    if blend_solid_1x1(hdc, rc, r, g, b, 72) {
                        return 1;
                    }
                }
            }
            let _ = PatBlt(hdc, rc.left, rc.top, w, h, BLACKNESS);
            1
        },
        || call_orig_fill_rect(hdc, lprc, hbr),
    )
}

unsafe extern "system" fn ext_text_out_w_hook(
    hdc: HDC,
    x: i32,
    y: i32,
    options: ETO_OPTIONS,
    lprect: *const RECT,
    lpstring: PCWSTR,
    c: u32,
    lp_dx: *const i32,
) -> BOOL {
    guard_hook(
        "ExtTextOutW",
        || {
            if IN_ALPHA_REPAIR.with(|f| f.get()) || !should_repair_dc(hdc) {
                return call_orig_ext_text_out_w(hdc, x, y, options, lprect, lpstring, c, lp_dx);
            }

            let has_opaque_rect = (options.0 & ETO_OPAQUE.0) != 0 && !lprect.is_null();
            if has_opaque_rect {
                let bk = GetBkColor(hdc).0;
                let hi = GetSysColor(COLOR_HIGHLIGHT);
                if bk != hi {
                    let rc_bg = *lprect;
                    let w = rc_bg.right - rc_bg.left;
                    let h = rc_bg.bottom - rc_bg.top;
                    if w > 0 && h > 0 {
                        if crate::glass_diag::is_diag_active() {
                            let hwnd_cls = crate::glass_diag::dc_hwnd_class(hdc);
                            crate::glass_diag::record_gdi_fill(
                                "ExtTextOutW_OPAQUE",
                                &hwnd_cls,
                                w,
                                h,
                                bk & 0x00FF_FFFF,
                                true,
                            );
                        }
                        let _ = PatBlt(hdc, rc_bg.left, rc_bg.top, w, h, BLACKNESS);
                        let r = (bk & 0xFF) as u8;
                        let g = ((bk >> 8) & 0xFF) as u8;
                        let b = ((bk >> 16) & 0xFF) as u8;
                        let spread = r.max(g).max(b).saturating_sub(r.min(g).min(b));
                        if spread > 25
                            && rc_bg.left < 100
                            && rc_bg.top < 40
                            && (36..=100).contains(&w)
                            && (16..=38).contains(&h)
                        {
                            let is_dark = explorer_tags_core::detect_system_theme("auto").is_dark;
                            crate::panel_glass::draw_file_tab_glass(
                                hdc, rc_bg, false, false, is_dark,
                            );
                        }
                    }
                }
            }

            if c == 0 || lpstring.is_null() {
                if has_opaque_rect {
                    return BOOL(1);
                }
                return call_orig_ext_text_out_w(hdc, x, y, options, lprect, lpstring, c, lp_dx);
            }

            let clean_options = ETO_OPTIONS(options.0 & !ETO_OPAQUE.0);
            let rc = if !lprect.is_null() {
                *lprect
            } else {
                let align = GetTextAlign(hdc);
                let unsupported_align =
                    (align.0 & (TA_CENTER.0 | TA_RIGHT.0 | TA_BOTTOM.0 | TA_BASELINE.0)) != 0;
                if (clean_options.0 & ETO_GLYPH_INDEX.0) != 0 || unsupported_align {
                    return call_orig_ext_text_out_w(
                        hdc, x, y, clean_options, lprect, lpstring, c, lp_dx,
                    );
                }
                let mut sz = SIZE::default();
                let pos = POINT { x, y };
                if windows::Win32::Graphics::Gdi::GetTextExtentPoint32W(
                    hdc,
                    std::slice::from_raw_parts(lpstring.as_ptr(), c as usize),
                    &mut sz,
                )
                .as_bool()
                {
                    RECT {
                        left: pos.x,
                        top: pos.y,
                        right: pos.x + sz.cx + 8,
                        bottom: pos.y + sz.cy + 4,
                    }
                } else {
                    return call_orig_ext_text_out_w(
                        hdc, x, y, clean_options, lprect, lpstring, c, lp_dx,
                    );
                }
            };

            IN_ALPHA_REPAIR.with(|f| f.set(true));
            let _guard = ReentrancyGuard;
            let local_x = x - rc.left;
            let local_y = y - rc.top;
            let ok = dual_pass_render_rect(hdc, rc, |mem_dc, mem_rc| {
                let ptr_rc = if !lprect.is_null() {
                    mem_rc as *const RECT
                } else {
                    std::ptr::null()
                };
                let _ = call_orig_ext_text_out_w(
                    mem_dc,
                    local_x,
                    local_y,
                    clean_options,
                    ptr_rc,
                    lpstring,
                    c,
                    lp_dx,
                );
            });
            if ok {
                BOOL(1)
            } else {
                call_orig_ext_text_out_w(hdc, x, y, clean_options, lprect, lpstring, c, lp_dx)
            }
        },
        || call_orig_ext_text_out_w(hdc, x, y, options, lprect, lpstring, c, lp_dx),
    )
}

unsafe fn call_orig_draw_text_w(
    hdc: HDC,
    lpchtext: PWSTR,
    cchtext: i32,
    lprc: *mut RECT,
    format: DRAW_TEXT_FORMAT,
) -> i32 {
    let addr = ORIG_DRAW_TEXT_W.load(Ordering::Acquire);
    if addr == 0 {
        return 0;
    }
    let f: FnDrawTextW = std::mem::transmute(addr);
    f(hdc, lpchtext, cchtext, lprc, format)
}

unsafe extern "system" fn draw_text_w_hook(
    hdc: HDC,
    lpchtext: PWSTR,
    cchtext: i32,
    lprc: *mut RECT,
    format: DRAW_TEXT_FORMAT,
) -> i32 {
    guard_hook(
        "DrawTextW",
        || {
            const DT_CALCRECT_FLAG: u32 = 0x0000_0400;
            if lprc.is_null()
                || lpchtext.is_null()
                || (format.0 & DT_CALCRECT_FLAG) != 0
                || IN_ALPHA_REPAIR.with(|f| f.get())
                || !should_repair_dc(hdc)
            {
                return call_orig_draw_text_w(hdc, lpchtext, cchtext, lprc, format);
            }

            let rc = *lprc;
            IN_ALPHA_REPAIR.with(|f| f.set(true));
            let _guard = ReentrancyGuard;
            let mut height_res = 0i32;
            let ok = dual_pass_render_rect(hdc, rc, |mem_dc, mem_rc| {
                let h = call_orig_draw_text_w(mem_dc, lpchtext, cchtext, mem_rc, format);
                if h > 0 {
                    height_res = h;
                }
            });
            if ok {
                height_res.max(1)
            } else {
                call_orig_draw_text_w(hdc, lpchtext, cchtext, lprc, format)
            }
        },
        || call_orig_draw_text_w(hdc, lpchtext, cchtext, lprc, format),
    )
}

unsafe fn ensure_gdiplus_helpers() -> bool {
    if FN_GDIP_GET_SOLID_COLOR.load(Ordering::Acquire) != 0 {
        return true;
    }
    let Ok(hmod) = windows::Win32::System::LibraryLoader::GetModuleHandleW(windows::core::w!(
        "gdiplus.dll"
    )) else {
        return false;
    };
    let resolve = |name: windows::core::PCSTR| -> usize {
        windows::Win32::System::LibraryLoader::GetProcAddress(hmod, name)
            .map(|p| p as usize)
            .unwrap_or(0)
    };
    let t = resolve(windows::core::s!("GdipGetBrushType"));
    let c = resolve(windows::core::s!("GdipGetSolidFillColor"));
    let lc = resolve(windows::core::s!("GdipGetLineColors"));
    let cr = resolve(windows::core::s!("GdipCreateSolidFill"));
    let del = resolve(windows::core::s!("GdipDeleteBrush"));
    let gm = resolve(windows::core::s!("GdipGetCompositingMode"));
    let sm = resolve(windows::core::s!("GdipSetCompositingMode"));
    if t == 0 || c == 0 || cr == 0 || del == 0 || gm == 0 || sm == 0 {
        return false;
    }
    FN_GDIP_GET_BRUSH_TYPE.store(t, Ordering::Release);
    FN_GDIP_GET_SOLID_COLOR.store(c, Ordering::Release);
    FN_GDIP_GET_LINE_COLORS.store(lc, Ordering::Release);
    FN_GDIP_CREATE_SOLID_FILL.store(cr, Ordering::Release);
    FN_GDIP_DELETE_BRUSH.store(del, Ordering::Release);
    FN_GDIP_GET_COMP_MODE.store(gm, Ordering::Release);
    FN_GDIP_SET_COMP_MODE.store(sm, Ordering::Release);
    true
}

unsafe extern "system" fn gdip_fill_rectangle_hook(
    graphics: *mut c_void,
    brush: *mut c_void,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
) -> i32 {
    let orig_addr = ORIG_GDIP_FILL_RECT.load(Ordering::Acquire);
    let call_orig = |g: *mut c_void, b: *mut c_void| -> i32 {
        if orig_addr == 0 {
            return 0;
        }
        let f: FnGdipFillRectangle = std::mem::transmute(orig_addr);
        f(g, b, x, y, w, h)
    };
    guard_hook(
        "GdipFillRectangle",
        || {
            if graphics.is_null()
                || brush.is_null()
                || IN_ALPHA_REPAIR.with(|f| f.get())
                || !crate::explorer_glass::is_current_thread_under_active_glass()
                || !crate::explorer_glass::current_glass_areas().toolbar
                || !ensure_gdiplus_helpers()
            {
                return call_orig(graphics, brush);
            }

            let get_type: FnGdipGetBrushType =
                std::mem::transmute(FN_GDIP_GET_BRUSH_TYPE.load(Ordering::Acquire));
            let mut brush_type = -1i32;
            if get_type(brush, &mut brush_type) != 0 {
                return call_orig(graphics, brush);
            }

            let mut argb = 0u32;
            if brush_type == 0 {
                let get_color: FnGdipGetSolidFillColor =
                    std::mem::transmute(FN_GDIP_GET_SOLID_COLOR.load(Ordering::Acquire));
                if get_color(brush, &mut argb) != 0 {
                    return call_orig(graphics, brush);
                }
            } else if brush_type == 4 {
                let lc_addr = FN_GDIP_GET_LINE_COLORS.load(Ordering::Acquire);
                if lc_addr == 0 {
                    return call_orig(graphics, brush);
                }
                let get_line_colors: FnGdipGetLineColors = std::mem::transmute(lc_addr);
                let mut cols = [0u32; 2];
                if get_line_colors(brush, cols.as_mut_ptr()) != 0 {
                    return call_orig(graphics, brush);
                }
                argb = cols[0];
            } else {
                return call_orig(graphics, brush);
            }

            let is_dark = explorer_tags_core::detect_system_theme("auto").is_dark;
            let action = classify_gdip_ribbon_fill(argb, w, h, is_dark);
            if crate::glass_diag::is_diag_active() {
                crate::glass_diag::record_gdi_fill(
                    "GdipFillRectangle",
                    "UIRibbon",
                    w.round() as i32,
                    h.round() as i32,
                    argb & 0x00FF_FFFF,
                    action != GdipRibbonAction::PassThrough,
                );
            }
            if action == GdipRibbonAction::PassThrough {
                return call_orig(graphics, brush);
            }

            let create_solid: FnGdipCreateSolidFill =
                std::mem::transmute(FN_GDIP_CREATE_SOLID_FILL.load(Ordering::Acquire));
            let delete_brush: FnGdipDeleteBrush =
                std::mem::transmute(FN_GDIP_DELETE_BRUSH.load(Ordering::Acquire));
            let get_mode: FnGdipGetCompositingMode =
                std::mem::transmute(FN_GDIP_GET_COMP_MODE.load(Ordering::Acquire));
            let set_mode: FnGdipSetCompositingMode =
                std::mem::transmute(FN_GDIP_SET_COMP_MODE.load(Ordering::Acquire));

            let mut prev_mode = 0i32;
            let _ = get_mode(graphics, &mut prev_mode);

            // 1. Clear target rect to transparent using CompositingModeSourceCopy (1)
            let mut clear_brush: *mut c_void = std::ptr::null_mut();
            let res = if create_solid(0x0000_0000, &mut clear_brush) == 0 && !clear_brush.is_null() {
                let _ = set_mode(graphics, 1);
                let r1 = call_orig(graphics, clear_brush);
                let _ = delete_brush(clear_brush);

                if let GdipRibbonAction::ReplaceWithArgb(new_argb) = action {
                    let mut tint_brush: *mut c_void = std::ptr::null_mut();
                    if create_solid(new_argb, &mut tint_brush) == 0 && !tint_brush.is_null() {
                        let _ = set_mode(graphics, 0); // CompositingModeSourceOver
                        let _ = call_orig(graphics, tint_brush);
                        let _ = delete_brush(tint_brush);
                    }
                }
                let _ = set_mode(graphics, prev_mode);
                r1
            } else {
                call_orig(graphics, brush)
            };
            res
        },
        || call_orig(graphics, brush),
    )
}

unsafe fn call_orig_uiribbon_pat_blt(
    hdc: HDC,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    rop: ROP_CODE,
) -> BOOL {
    let addr = ORIG_UIRIBBON_PAT_BLT.load(Ordering::Acquire);
    if addr == 0 {
        return PatBlt(hdc, x, y, w, h, rop);
    }
    let f: FnPatBlt = std::mem::transmute(addr);
    f(hdc, x, y, w, h, rop)
}

unsafe extern "system" fn uiribbon_pat_blt_hook(
    hdc: HDC,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    rop: ROP_CODE,
) -> BOOL {
    guard_hook(
        "UIRibbon::PatBlt",
        || {
            if rop != PATCOPY
                || w <= 0
                || h <= 0
                || IN_ALPHA_REPAIR.with(|f| f.get())
                || !crate::explorer_glass::is_current_thread_under_active_glass()
                || !crate::explorer_glass::current_glass_areas().toolbar
            {
                return call_orig_uiribbon_pat_blt(hdc, x, y, w, h, rop);
            }
            let hbr = HBRUSH(GetCurrentObject(hdc, OBJ_BRUSH).0);
            let rgb_opt = resolve_brush_rgb(hdc, hbr);
            if crate::glass_diag::is_diag_active() {
                let rgb = rgb_opt
                    .map(|(r, g, b)| ((r as u32) << 16) | ((g as u32) << 8) | (b as u32))
                    .unwrap_or(0xFF_FFFF);
                let hwnd_cls = crate::glass_diag::dc_hwnd_class(hdc);
                crate::glass_diag::record_gdi_fill("UIRibbon::PatBlt", &hwnd_cls, w, h, rgb, w > 2 && h > 2);
            }
            if w <= 2 || h <= 2 {
                return call_orig_uiribbon_pat_blt(hdc, x, y, w, h, rop);
            }
            if let Some((r, g, b)) = rgb_opt {
                let spread = r.max(g).max(b).saturating_sub(r.min(g).min(b));
                if spread > 24 {
                    let _ = PatBlt(hdc, x, y, w, h, BLACKNESS);
                    if (36..=120).contains(&w) && (16..=42).contains(&h) {
                        let is_dark = explorer_tags_core::detect_system_theme("auto").is_dark;
                        let rc = RECT {
                            left: x,
                            top: y,
                            right: x + w,
                            bottom: y + h,
                        };
                        crate::panel_glass::draw_file_tab_glass(hdc, rc, false, false, is_dark);
                    } else {
                        let rc = RECT {
                            left: x,
                            top: y,
                            right: x + w,
                            bottom: y + h,
                        };
                        let _ = blend_solid_1x1(hdc, rc, r, g, b, 36);
                    }
                    return BOOL(1);
                }
            }
            let _ = PatBlt(hdc, x, y, w, h, BLACKNESS);
            BOOL(1)
        },
        || call_orig_uiribbon_pat_blt(hdc, x, y, w, h, rop),
    )
}

unsafe fn call_orig_uiribbon_gradient_fill(
    hdc: HDC,
    p_vertex: *const TRIVERTEX,
    n_vertex: u32,
    p_mesh: *const c_void,
    n_mesh: u32,
    ul_mode: u32,
) -> BOOL {
    let addr = ORIG_UIRIBBON_GRADIENT_FILL.load(Ordering::Acquire);
    if addr == 0 {
        return BOOL(0);
    }
    let f: FnGdiGradientFill = std::mem::transmute(addr);
    f(hdc, p_vertex, n_vertex, p_mesh, n_mesh, ul_mode)
}

unsafe extern "system" fn uiribbon_gradient_fill_hook(
    hdc: HDC,
    p_vertex: *const TRIVERTEX,
    n_vertex: u32,
    p_mesh: *const c_void,
    n_mesh: u32,
    ul_mode: u32,
) -> BOOL {
    guard_hook(
        "UIRibbon::GdiGradientFill",
        || {
            if p_vertex.is_null()
                || n_vertex < 2
                || IN_ALPHA_REPAIR.with(|f| f.get())
                || !crate::explorer_glass::is_current_thread_under_active_glass()
                || !crate::explorer_glass::current_glass_areas().toolbar
            {
                return call_orig_uiribbon_gradient_fill(
                    hdc, p_vertex, n_vertex, p_mesh, n_mesh, ul_mode,
                );
            }
            let verts = std::slice::from_raw_parts(p_vertex, n_vertex as usize);
            let mut min_x = i32::MAX;
            let mut min_y = i32::MAX;
            let mut max_x = i32::MIN;
            let mut max_y = i32::MIN;
            for v in verts {
                min_x = min_x.min(v.x);
                min_y = min_y.min(v.y);
                max_x = max_x.max(v.x);
                max_y = max_y.max(v.y);
            }
            let w = max_x - min_x;
            let h = max_y - min_y;
            if w <= 0 || h <= 0 {
                return BOOL(1);
            }
            let r = (verts[0].Red >> 8) as u8;
            let g = (verts[0].Green >> 8) as u8;
            let b = (verts[0].Blue >> 8) as u8;
            let spread = r.max(g).max(b).saturating_sub(r.min(g).min(b));
            if crate::glass_diag::is_diag_active() {
                let rgb = ((r as u32) << 16) | ((g as u32) << 8) | (b as u32);
                let hwnd_cls = crate::glass_diag::dc_hwnd_class(hdc);
                crate::glass_diag::record_gdi_fill(
                    "UIRibbon::GdiGradientFill",
                    &hwnd_cls,
                    w,
                    h,
                    rgb,
                    true,
                );
            }
            let rc = RECT {
                left: min_x,
                top: min_y,
                right: max_x,
                bottom: max_y,
            };
            let _ = PatBlt(hdc, min_x, min_y, w, h, BLACKNESS);
            if spread > 24 {
                if (36..=120).contains(&w) && (16..=42).contains(&h) {
                    let is_dark = explorer_tags_core::detect_system_theme("auto").is_dark;
                    crate::panel_glass::draw_file_tab_glass(hdc, rc, false, false, is_dark);
                } else {
                    let _ = blend_solid_1x1(hdc, rc, r, g, b, 36);
                }
            }
            BOOL(1)
        },
        || call_orig_uiribbon_gradient_fill(hdc, p_vertex, n_vertex, p_mesh, n_mesh, ul_mode),
    )
}

unsafe fn call_orig_overflow_pat_blt(
    hdc: HDC,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    rop: ROP_CODE,
) -> BOOL {
    let addr = ORIG_OVERFLOW_PAT_BLT.load(Ordering::Acquire);
    if addr == 0 {
        return PatBlt(hdc, x, y, w, h, rop);
    }
    let f: FnPatBlt = std::mem::transmute(addr);
    f(hdc, x, y, w, h, rop)
}

unsafe extern "system" fn overflow_pat_blt_hook(
    hdc: HDC,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    rop: ROP_CODE,
) -> BOOL {
    guard_hook(
        "Overflow::PatBlt",
        || {
            if rop != PATCOPY
                || w <= 0
                || h <= 0
                || IN_ALPHA_REPAIR.with(|f| f.get())
                || !crate::tray_overflow_glass::is_dc_or_thread_under_active_overflow(hdc)
            {
                return call_orig_overflow_pat_blt(hdc, x, y, w, h, rop);
            }
            crate::tray_overflow_glass::record_overflow_patblt();
            let hbr = HBRUSH(GetCurrentObject(hdc, OBJ_BRUSH).0);
            if let Some((r, g, b)) = resolve_brush_rgb(hdc, hbr) {
                let spread = r.max(g).max(b).saturating_sub(r.min(g).min(b));
                if spread > 16 {
                    let rc = RECT {
                        left: x,
                        top: y,
                        right: x + w,
                        bottom: y + h,
                    };
                    let _ = PatBlt(hdc, x, y, w, h, BLACKNESS);
                    if blend_solid_1x1(hdc, rc, r, g, b, 64) {
                        return BOOL(1);
                    }
                }
            }
            let _ = PatBlt(hdc, x, y, w, h, BLACKNESS);
            BOOL(1)
        },
        || call_orig_overflow_pat_blt(hdc, x, y, w, h, rop),
    )
}

pub unsafe fn ensure_lazy_iat_hooks_installed() {
    let targets = [
        "explorerframe.dll",
        "dui70.dll",
        "shell32.dll",
        "comctl32.dll",
        "uiribbon.dll",
        "browseui.dll",
        "shlwapi.dll",
        "windows.storage.dll",
    ];
    let patched_set = PATCHED_MODULES.get_or_init(|| Mutex::new(HashSet::new()));
    let mut new_patches = Vec::new();
    for module in targets {
        if patched_set
            .lock()
            .map(|s| s.contains(module))
            .unwrap_or(false)
        {
            continue;
        }
        let mut any_patched = false;
        if let Some(patch) = install_iat_hook(
            module,
            "gdi32.dll",
            "ExtTextOutW",
            ext_text_out_w_hook as *const () as usize,
        ) {
            let _ = ORIG_EXT_TEXT_OUT_W.compare_exchange(
                0,
                patch.original,
                Ordering::AcqRel,
                Ordering::Acquire,
            );
            new_patches.push(patch);
            any_patched = true;
        }
        if let Some(patch) = install_iat_hook(
            module,
            "user32.dll",
            "DrawTextW",
            draw_text_w_hook as *const () as usize,
        ) {
            let _ = ORIG_DRAW_TEXT_W.compare_exchange(
                0,
                patch.original,
                Ordering::AcqRel,
                Ordering::Acquire,
            );
            new_patches.push(patch);
            any_patched = true;
        }
        if let Some(patch) = install_iat_hook(
            module,
            "user32.dll",
            "FillRect",
            fill_rect_hook as *const () as usize,
        ) {
            let _ = ORIG_FILL_RECT.compare_exchange(
                0,
                patch.original,
                Ordering::AcqRel,
                Ordering::Acquire,
            );
            new_patches.push(patch);
            any_patched = true;
        }
        if module == "uiribbon.dll" {
            if let Some(patch) = install_iat_hook(
                module,
                "gdiplus.dll",
                "GdipFillRectangle",
                gdip_fill_rectangle_hook as *const () as usize,
            ) {
                let _ = ORIG_GDIP_FILL_RECT.compare_exchange(
                    0,
                    patch.original,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                );
                new_patches.push(patch);
                any_patched = true;
            }
            if let Some(patch) = install_iat_hook(
                module,
                "gdi32.dll",
                "PatBlt",
                uiribbon_pat_blt_hook as *const () as usize,
            ) {
                let _ = ORIG_UIRIBBON_PAT_BLT.compare_exchange(
                    0,
                    patch.original,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                );
                new_patches.push(patch);
                any_patched = true;
            }
            if let Some(patch) = install_iat_hook(
                module,
                "gdi32.dll",
                "GdiGradientFill",
                uiribbon_gradient_fill_hook as *const () as usize,
            ) {
                let _ = ORIG_UIRIBBON_GRADIENT_FILL.compare_exchange(
                    0,
                    patch.original,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                );
                new_patches.push(patch);
                any_patched = true;
            }
        }
        if any_patched {
            if let Ok(mut guard) = patched_set.lock() {
                guard.insert(module.to_string());
            }
        }
    }

    for (module, key) in [
        ("explorer.exe", "explorer.exe:overflow"),
        ("comctl32.dll", "comctl32.dll:overflow"),
    ] {
        if patched_set
            .lock()
            .map(|s| s.contains(key))
            .unwrap_or(false)
        {
            continue;
        }
        let mut any_patched = false;
        if let Some(patch) =
            install_iat_hook(module, "", "FillRect", fill_rect_hook as *const () as usize)
        {
            let _ = ORIG_FILL_RECT.compare_exchange(
                0,
                patch.original,
                Ordering::AcqRel,
                Ordering::Acquire,
            );
            new_patches.push(patch);
            any_patched = true;
        }
        if let Some(patch) =
            install_iat_hook(module, "", "PatBlt", overflow_pat_blt_hook as *const () as usize)
        {
            let _ = ORIG_OVERFLOW_PAT_BLT.compare_exchange(
                0,
                patch.original,
                Ordering::AcqRel,
                Ordering::Acquire,
            );
            new_patches.push(patch);
            any_patched = true;
        }
        if any_patched {
            if let Ok(mut guard) = patched_set.lock() {
                guard.insert(key.to_string());
            }
        }
    }

    if !new_patches.is_empty() {
        let store = IAT_PATCHES.get_or_init(|| Mutex::new(Vec::new()));
        if let Ok(mut guard) = store.lock() {
            guard.extend(new_patches);
        }
    }
}

pub unsafe fn install_gdi_alpha_hooks() {
    if let Some(addr) = resolve_uxtheme_proc("BeginBufferedPaint") {
        if let Ok(orig) = MinHook::create_hook(
            addr as *mut c_void,
            begin_buffered_paint_hook as *mut c_void,
        ) {
            ORIG_BEGIN_BUFFERED_PAINT.store(orig as usize, Ordering::Release);
        }
    }
    if let Some(addr) = resolve_uxtheme_proc("DrawThemeText") {
        if let Ok(orig) = MinHook::create_hook(addr as *mut c_void, draw_theme_text_hook as *mut c_void) {
            ORIG_DRAW_THEME_TEXT.store(orig as usize, Ordering::Release);
        }
    }
    if let Some(addr) = resolve_uxtheme_proc("DrawThemeTextEx") {
        if let Ok(orig) =
            MinHook::create_hook(addr as *mut c_void, draw_theme_text_ex_hook as *mut c_void)
        {
            ORIG_DRAW_THEME_TEXT_EX.store(orig as usize, Ordering::Release);
        }
    }

    ensure_lazy_iat_hooks_installed();
}

pub unsafe fn uninstall_gdi_alpha_iat_hooks() {
    if let Some(store) = IAT_PATCHES.get() {
        if let Ok(mut guard) = store.lock() {
            for patch in guard.iter() {
                restore_iat_hook(patch);
            }
            guard.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_dual_pass_alpha_extraction_black_white_and_colored_text() {
        // Pixel 0: untouched background (black=0,0,0, white=255,255,255) -> alpha=0
        // Pixel 1: opaque black text (black=0,0,0, white=0,0,0) -> alpha=255, rgb=0,0,0
        // Pixel 2: opaque white text (black=255,255,255, white=255,255,255) -> alpha=255, rgb=255,255,255
        // Pixel 3: 50% anti-aliased colored text RGB(200,100,40) at ~50% (alpha=128):
        //   black = (20, 50, 100), white = (147, 177, 227) => diff = 127 => alpha = 128
        let mut black = vec![
            0, 0, 0, 0, // pixel 0
            0, 0, 0, 0, // pixel 1
            255, 255, 255, 0, // pixel 2
            20, 50, 100, 0, // pixel 3 (B, G, R, X)
        ];
        let white = vec![
            255, 255, 255, 0, // pixel 0
            0, 0, 0, 0, // pixel 1
            255, 255, 255, 0, // pixel 2
            147, 177, 227, 0, // pixel 3
        ];

        extract_dual_pass_premultiplied_bgra_in_place(&mut black, &white);

        assert_eq!(&black[0..4], &[0, 0, 0, 0]);
        assert_eq!(&black[4..8], &[0, 0, 0, 255]);
        assert_eq!(&black[8..12], &[255, 255, 255, 255]);
        assert_eq!(black[15], 128);
        assert_eq!(&black[12..15], &[20, 50, 100]);
    }

    #[test]
    fn test_gdip_ribbon_fill_classification() {
        // Tiny icon pixels stay untouched
        assert_eq!(
            classify_gdip_ribbon_fill(0xFFCC_00AA, 14.0, 14.0, true),
            GdipRibbonAction::PassThrough
        );
        // Large dark Ribbon background -> clear transparent
        assert_eq!(
            classify_gdip_ribbon_fill(0xFF19_1919, 800.0, 96.0, true),
            GdipRibbonAction::ClearTransparent
        );
        // 1px separator -> delicate divider
        assert_eq!(
            classify_gdip_ribbon_fill(0xFF40_4040, 1.0, 22.0, true),
            GdipRibbonAction::ReplaceWithArgb(0x22FF_FFFF)
        );
        // Neon magenta File tab -> translucent frosted tint
        assert_eq!(
            classify_gdip_ribbon_fill(0xFFD0_00C0, 56.0, 24.0, true),
            GdipRibbonAction::ReplaceWithArgb(0x24D0_00C0)
        );
    }

    #[test]
    fn test_sse2_dual_pass_matches_scalar_bit_exact() {
        let mut seed: u32 = 0x1234_5678;
        let mut next_byte = || -> u8 {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed >> 16) as u8
        };

        for pixel_count in [0usize, 1, 2, 3, 4, 5, 7, 8, 15, 16, 17, 63, 257, 1024] {
            let mut black_sse = vec![0u8; pixel_count * 4];
            let mut white = vec![0u8; pixel_count * 4];
            for idx in 0..pixel_count * 4 {
                black_sse[idx] = next_byte();
                white[idx] = next_byte();
            }
            if pixel_count >= 4 {
                // Force boundary pixels: full transparent, full opaque black, full opaque white, w < b clamp
                black_sse[0..4].copy_from_slice(&[0, 0, 0, 0]);
                white[0..4].copy_from_slice(&[255, 255, 255, 0]);
                black_sse[4..8].copy_from_slice(&[0, 0, 0, 0]);
                white[4..8].copy_from_slice(&[0, 0, 0, 0]);
                black_sse[8..12].copy_from_slice(&[255, 255, 255, 0]);
                white[8..12].copy_from_slice(&[255, 255, 255, 0]);
                black_sse[12..16].copy_from_slice(&[240, 200, 180, 0]);
                white[12..16].copy_from_slice(&[10, 5, 0, 0]);
            }
            let mut black_scalar = black_sse.clone();
            extract_dual_pass_premultiplied_bgra_in_place(&mut black_sse, &white);
            extract_dual_pass_premultiplied_bgra_scalar(&mut black_scalar, &white);
            assert_eq!(black_sse, black_scalar, "mismatch at {pixel_count} pixels");
        }
    }

    #[test]
    fn test_dual_surface_caps_persistent_dib_and_handles_oversized_rect() {
        release_thread_scratch();
        // SAFETY: Creating a throwaway 1x1 memory DC to exercise `dual_pass_render_rect` safely in unit tests.
        unsafe {
            let dst_dc = CreateCompatibleDC(HDC::default());
            assert!(!dst_dc.is_invalid());
            let mut drew_small = false;
            let ok_small = dual_pass_render_rect(
                dst_dc,
                RECT {
                    left: 0,
                    top: 0,
                    right: 200,
                    bottom: 48,
                },
                |_dc, _rc| {
                    drew_small = true;
                },
            );
            assert!(ok_small && drew_small);

            let mut drew_big = false;
            let ok_big = dual_pass_render_rect(
                dst_dc,
                RECT {
                    left: 0,
                    top: 0,
                    right: 2000,
                    bottom: 400,
                },
                |_dc, _rc| {
                    drew_big = true;
                },
            );
            assert!(ok_big && drew_big);
            let _ = DeleteDC(dst_dc);
        }

        DUAL_SURFACE.with(|cell| {
            let b = cell.borrow();
            let surf = b.as_ref().expect("persistent scratch should exist after small draw");
            assert!(surf.width <= 1024, "persistent width exceeded cap: {}", surf.width);
            assert!(surf.height <= 128, "persistent height exceeded cap: {}", surf.height);
        });

        release_thread_scratch();
        DUAL_SURFACE.with(|cell| {
            assert!(cell.borrow().is_none(), "release_thread_scratch must drop persistent DIB");
        });
    }
}
