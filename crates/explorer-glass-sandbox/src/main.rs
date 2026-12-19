use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Instant;

use explorer_glass_core::{
    GlassConfig, GlassGraphicsContext, GlassSurface, HighlightEdge, NoisePattern,
};
use explorer_glass_dwm::{run_in_process_probe, run_or_load_cached_probe, DwmBackendCapability};
use windows::core::w;
use windows::Win32::Foundation::{BOOL, COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, ClientToScreen, CreateFontW, DeleteObject, EndPaint, InvalidateRect, PatBlt,
    SelectObject, BLACKNESS, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET,
    DEFAULT_PITCH, DT_LEFT, DT_WORDBREAK, FF_DONTCARE, FW_NORMAL, FW_SEMIBOLD, HFONT, HGDIOBJ,
    HDC, OUT_DEFAULT_PRECIS, PAINTSTRUCT,
};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{
    BeginBufferedPaint, BufferedPaintInit, BufferedPaintUnInit, CloseThemeData, DrawThemeTextEx,
    EndBufferedPaint, OpenThemeData, BPBF_TOPDOWNDIB, BPPF_ERASE, BP_PAINTPARAMS, DTTOPTS,
    DTT_COMPOSITED, DTT_TEXTCOLOR, HTHEME,
};
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    VK_DOWN, VK_ESCAPE, VK_LEFT, VK_RIGHT, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect, GetMessageW,
    GetWindowLongPtrW, GetWindowRect, KillTimer, LoadCursorW, PostQuitMessage, RegisterClassW,
    SetTimer, SetWindowLongPtrW, ShowWindow, TranslateMessage, CS_HREDRAW, CS_VREDRAW,
    CW_USEDEFAULT, GWLP_USERDATA, HMENU, IDC_ARROW, MSG, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER,
    SW_SHOWNORMAL, WINDOWPOS, WM_ACTIVATE, WM_DESTROY, WM_DISPLAYCHANGE, WM_DPICHANGED,
    WM_ERASEBKGND, WM_KEYDOWN, WM_NCCREATE, WM_PAINT, WM_SETTINGCHANGE, WM_SHOWWINDOW, WM_SIZE,
    WM_TIMER, WM_WINDOWPOSCHANGED, WM_WINDOWPOSCHANGING, WNDCLASSW, WS_OVERLAPPEDWINDOW,
    WS_VISIBLE,
};

struct SandboxState {
    ctx: GlassGraphicsContext,
    surface: Option<GlassSurface>,
    detected_cap: DwmBackendCapability,
    force_fallback: bool,
    config: GlassConfig,
    is_dark: bool,
    alt_tint_boost: bool,
    sync_count: u64,
    last_sync_us: u128,
    client_dx: i32,
    client_dy: i32,
    theme: HTHEME,
    font_title: HFONT,
    font_body: HFONT,
}

impl SandboxState {
    fn current_capability(&self) -> DwmBackendCapability {
        if self.force_fallback {
            DwmBackendCapability::FallbackFrosted {
                reason: "Forced by user (F)".to_string(),
            }
        } else {
            self.detected_cap.clone()
        }
    }

    fn current_style(&self) -> explorer_glass_core::SurfaceStyle {
        let mut style = self.config.surface_style_for_theme(self.is_dark);
        if self.alt_tint_boost {
            style.tint.opacity = (style.tint.opacity + 0.25).min(0.9);
        }
        style
    }

    fn reattach(&mut self, hwnd: HWND) {
        self.surface = None;
        let cap = self.current_capability();
        let style = self.current_style();
        match GlassSurface::attach(&self.ctx, hwnd, &cap, &style) {
            Ok(surf) => self.surface = Some(surf),
            Err(e) => eprintln!("GlassSurface::attach failed: {e}"),
        }
    }

    fn apply_style(&mut self, animate_ms: Option<u32>) {
        let style = self.current_style();
        if let Some(surf) = &mut self.surface {
            let _ = surf.apply_style(&self.ctx, &style, animate_ms);
        }
    }

    fn refresh_client_delta(&mut self, hwnd: HWND) {
        let mut wr = RECT::default();
        let mut pt = POINT { x: 0, y: 0 };
        // SAFETY: Querying window rect and client-area origin to cache frame delta for `WM_WINDOWPOSCHANGING`.
        unsafe {
            if GetWindowRect(hwnd, &mut wr).is_ok() && ClientToScreen(hwnd, &mut pt).as_bool() {
                self.client_dx = pt.x - wr.left;
                self.client_dy = pt.y - wr.top;
            }
        }
    }

    fn sync_position_fast(&mut self, origin: (i32, i32)) {
        let t0 = Instant::now();
        if let Some(surf) = &mut self.surface {
            let _ = surf.sync_position_fast(&self.ctx, origin);
            self.sync_count += 1;
            self.last_sync_us = t0.elapsed().as_micros();
        }
    }

    fn sync_geometry(&mut self, hwnd: HWND, refresh_z_order: bool, refresh_monitors: bool) {
        let t0 = Instant::now();
        if let Some(surf) = &mut self.surface {
            let _ = surf.sync_window_geometry_opts(&self.ctx, hwnd, refresh_z_order, refresh_monitors);
            self.sync_count += 1;
            self.last_sync_us = t0.elapsed().as_micros();
        }
    }

    fn ensure_z_order(&mut self) {
        if let Some(surf) = &mut self.surface {
            let _ = surf.ensure_z_order(&self.ctx);
        }
    }
}

impl Drop for SandboxState {
    fn drop(&mut self) {
        self.surface = None;
        // SAFETY: Releasing Win32 theme and GDI font handles owned by `SandboxState`.
        unsafe {
            if !self.theme.is_invalid() {
                let _ = CloseThemeData(self.theme);
            }
            if !self.font_title.0.is_null() {
                let _ = DeleteObject(HGDIOBJ(self.font_title.0));
            }
            if !self.font_body.0.is_null() {
                let _ = DeleteObject(HGDIOBJ(self.font_body.0));
            }
        }
    }
}

fn cache_dir() -> PathBuf {
    std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("ExplorerTags")
}

fn main() -> ExitCode {
    if std::env::args().any(|a| a == "--probe-dwm") {
        let report = run_in_process_probe();
        let json = serde_json::to_string_pretty(&report).unwrap_or_else(|_| "{}".to_string());
        println!("{json}");
        return if report.seh_fault {
            ExitCode::from(2)
        } else {
            ExitCode::SUCCESS
        };
    }

    // SAFETY: Configuring Per-Monitor v2 DPI awareness, STA COM, and BufferedPaint for sandbox window.
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let com_ok = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
        let _ = BufferedPaintInit();

        let code = run_sandbox_window();

        let _ = BufferedPaintUnInit();
        if com_ok {
            CoUninitialize();
        }
        code
    }
}

unsafe fn run_sandbox_window() -> ExitCode {
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("glass-sandbox.exe"));
    let probe = run_or_load_cached_probe(&exe, &cache_dir());

    let ctx = match GlassGraphicsContext::new() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("Failed to initialize DirectComposition context: {e}");
            return ExitCode::from(1);
        }
    };

    let hinst = GetModuleHandleW(None).unwrap_or_default();
    let class_name = w!("ExplorerGlassSandboxWnd");
    let wc = WNDCLASSW {
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(wnd_proc),
        hInstance: hinst.into(),
        hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
        lpszClassName: class_name,
        ..Default::default()
    };
    RegisterClassW(&wc);

    let font_title = CreateFontW(
        -26,
        0,
        0,
        0,
        FW_SEMIBOLD.0 as i32,
        0,
        0,
        0,
        DEFAULT_CHARSET.0 as u32,
        OUT_DEFAULT_PRECIS.0 as u32,
        CLIP_DEFAULT_PRECIS.0 as u32,
        CLEARTYPE_QUALITY.0 as u32,
        (DEFAULT_PITCH.0 | FF_DONTCARE.0) as u32,
        w!("Segoe UI"),
    );
    let font_body = CreateFontW(
        -15,
        0,
        0,
        0,
        FW_NORMAL.0 as i32,
        0,
        0,
        0,
        DEFAULT_CHARSET.0 as u32,
        OUT_DEFAULT_PRECIS.0 as u32,
        CLIP_DEFAULT_PRECIS.0 as u32,
        CLEARTYPE_QUALITY.0 as u32,
        (DEFAULT_PITCH.0 | FF_DONTCARE.0) as u32,
        w!("Segoe UI"),
    );

    let cfg = GlassConfig {
        mode: explorer_glass_core::ExplorerBackdropMode::Glass,
        ..Default::default()
    };

    let state = Box::new(SandboxState {
        ctx,
        surface: None,
        detected_cap: probe.backend,
        force_fallback: false,
        config: cfg,
        is_dark: true,
        alt_tint_boost: false,
        sync_count: 0,
        last_sync_us: 0,
        client_dx: 8,
        client_dy: 31,
        theme: HTHEME::default(),
        font_title,
        font_body,
    });
    let state_ptr = Box::into_raw(state);

    let hwnd = match CreateWindowExW(
        Default::default(),
        class_name,
        w!("Explorer Glass Sandbox — DirectComposition 120+ FPS"),
        WS_OVERLAPPEDWINDOW | WS_VISIBLE,
        CW_USEDEFAULT,
        CW_USEDEFAULT,
        960,
        620,
        None,
        HMENU::default(),
        hinst,
        Some(state_ptr as *const _),
    ) {
        Ok(h) => h,
        Err(e) => {
            drop(Box::from_raw(state_ptr));
            eprintln!("CreateWindowExW failed: {e}");
            return ExitCode::from(1);
        }
    };

    {
        let st = &mut *state_ptr;
        let mut theme = OpenThemeData(hwnd, w!("TEXTSTYLE"));
        if theme.is_invalid() {
            theme = OpenThemeData(hwnd, w!("Window"));
        }
        st.theme = theme;
        let dark = BOOL(if st.is_dark { 1 } else { 0 });
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark as *const BOOL as *const _,
            std::mem::size_of::<BOOL>() as u32,
        );
        st.refresh_client_delta(hwnd);
        st.reattach(hwnd);
    }

    let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
    let _ = SetTimer(hwnd, 1, 250, None);

    let mut msg = MSG::default();
    while GetMessageW(&mut msg, None, 0, 0).as_bool() {
        let _ = TranslateMessage(&msg);
        DispatchMessageW(&msg);
    }

    ExitCode::SUCCESS
}

unsafe fn draw_composited_text_in_dc(
    theme: HTHEME,
    mem_dc: HDC,
    font: HFONT,
    text: &str,
    rect: &RECT,
    color: u32,
) {
    let wide: Vec<u16> = text.encode_utf16().collect();
    let old_font = if !font.0.is_null() {
        SelectObject(mem_dc, HGDIOBJ(font.0))
    } else {
        HGDIOBJ::default()
    };
    let mut rc = *rect;
    let opts = DTTOPTS {
        dwSize: std::mem::size_of::<DTTOPTS>() as u32,
        dwFlags: DTT_COMPOSITED | DTT_TEXTCOLOR,
        crText: COLORREF(color),
        ..Default::default()
    };
    // TEXT_BODYTEXT = 4 in TEXTSTYLE theme.
    let _ = DrawThemeTextEx(
        theme,
        mem_dc,
        4,
        0,
        &wide,
        DT_LEFT | DT_WORDBREAK,
        &mut rc,
        Some(&opts),
    );
    if !old_font.0.is_null() {
        SelectObject(mem_dc, old_font);
    }
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_NCCREATE {
        let cs = &*(lparam.0 as *const windows::Win32::UI::WindowsAndMessaging::CREATESTRUCTW);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }

    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut SandboxState;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let st = &mut *ptr;

    match msg {
        WM_ERASEBKGND => {
            let hdc = HDC(wparam.0 as *mut _);
            let mut rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut rc);
            let _ = PatBlt(hdc, 0, 0, rc.right - rc.left, rc.bottom - rc.top, BLACKNESS);
            LRESULT(1)
        }
        WM_WINDOWPOSCHANGING => {
            let wp = &*(lparam.0 as *const WINDOWPOS);
            if (wp.flags & SWP_NOMOVE).0 == 0 {
                st.sync_position_fast((wp.x, wp.y));
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_WINDOWPOSCHANGED => {
            let wp = &*(lparam.0 as *const WINDOWPOS);
            let size_changed = (wp.flags & SWP_NOSIZE).0 == 0;
            let z_changed = (wp.flags & SWP_NOZORDER).0 == 0;
            if size_changed {
                st.refresh_client_delta(hwnd);
                st.sync_geometry(hwnd, true, false);
            } else {
                if (wp.flags & SWP_NOMOVE).0 == 0 {
                    let mut wr = RECT::default();
                    let _ = GetWindowRect(hwnd, &mut wr);
                    st.sync_position_fast((wr.left, wr.top));
                }
                if z_changed {
                    st.ensure_z_order();
                }
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_SHOWWINDOW => {
            st.sync_geometry(hwnd, true, false);
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_SIZE | WM_DPICHANGED => {
            st.refresh_client_delta(hwnd);
            st.sync_geometry(hwnd, false, msg == WM_DPICHANGED);
            let _ = InvalidateRect(hwnd, None, true);
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_ACTIVATE => {
            st.ensure_z_order();
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_TIMER => {
            if wparam.0 == 1 {
                st.ensure_z_order();
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_DISPLAYCHANGE => {
            if let Some(surf) = &mut st.surface {
                let _ = surf.refresh_wallpaper(&st.ctx);
            }
            st.sync_geometry(hwnd, true, true);
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_SETTINGCHANGE => {
            if let Some(surf) = &mut st.surface {
                let _ = surf.refresh_wallpaper(&st.ctx);
                let _ = InvalidateRect(hwnd, None, true);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_KEYDOWN => {
            let vk = wparam.0 as u16;
            let mut redraw = true;
            match vk {
                0x31 => {
                    st.config.noise_pattern = NoisePattern::FineSand;
                    st.apply_style(None);
                }
                0x32 => {
                    st.config.noise_pattern = NoisePattern::CoarseMatte;
                    st.apply_style(None);
                }
                0x33 => {
                    st.config.noise_pattern = NoisePattern::RoughFrost;
                    st.apply_style(None);
                }
                x if x == VK_UP.0 => {
                    st.config.blur_radius = (st.config.blur_radius + 2.0).min(60.0);
                    st.apply_style(None);
                }
                x if x == VK_DOWN.0 => {
                    st.config.blur_radius = (st.config.blur_radius - 2.0).max(0.0);
                    st.apply_style(None);
                }
                x if x == VK_RIGHT.0 => {
                    st.config.noise_intensity = (st.config.noise_intensity + 0.02).min(0.60);
                    st.apply_style(None);
                }
                x if x == VK_LEFT.0 => {
                    st.config.noise_intensity = (st.config.noise_intensity - 0.02).max(0.0);
                    st.apply_style(None);
                }
                0x54 /* T */ => {
                    st.is_dark = !st.is_dark;
                    let dark = BOOL(if st.is_dark { 1 } else { 0 });
                    let _ = DwmSetWindowAttribute(
                        hwnd,
                        DWMWA_USE_IMMERSIVE_DARK_MODE,
                        &dark as *const BOOL as *const _,
                        std::mem::size_of::<BOOL>() as u32,
                    );
                    st.apply_style(Some(150));
                }
                0x48 /* H */ => {
                    st.config.highlight_enabled = !st.config.highlight_enabled;
                    st.apply_style(Some(150));
                }
                0x41 /* A */ => {
                    st.alt_tint_boost = !st.alt_tint_boost;
                    st.apply_style(Some(150));
                }
                0x46 /* F */ => {
                    st.force_fallback = !st.force_fallback;
                    st.reattach(hwnd);
                }
                x if x == VK_ESCAPE.0 => {
                    redraw = false;
                    let _ = DestroyWindow(hwnd);
                }
                _ => redraw = false,
            }
            if redraw {
                let _ = InvalidateRect(hwnd, None, true);
            }
            LRESULT(0)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            let mut rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut rc);
            let w = rc.right - rc.left;
            let h = rc.bottom - rc.top;
            let _ = PatBlt(hdc, 0, 0, w, h, BLACKNESS);

            let text_color: u32 = if st.is_dark { 0x00FFFFFF } else { 0x00181210 };
            let muted_color: u32 = if st.is_dark { 0x00F0E8E4 } else { 0x00342824 };
            let backend_name = st
                .surface
                .as_ref()
                .map(|s| s.active_backend())
                .unwrap_or("Detached");
            let wallpaper_status = if st
                .surface
                .as_ref()
                .map(|s| s.has_wallpaper_image())
                .unwrap_or(false)
            {
                "Active"
            } else {
                "Solid Color"
            };
            let icons_status = if st
                .surface
                .as_ref()
                .map(|s| s.has_desktop_icons_layer())
                .unwrap_or(false)
            {
                "Active"
            } else {
                "Off"
            };

            let params = BP_PAINTPARAMS {
                cbSize: std::mem::size_of::<BP_PAINTPARAMS>() as u32,
                dwFlags: BPPF_ERASE,
                ..Default::default()
            };
            let mut mem_dc = HDC::default();
            let hbp = BeginBufferedPaint(hdc, &rc, BPBF_TOPDOWNDIB, Some(&params), &mut mem_dc);
            if hbp != 0 && !mem_dc.0.is_null() {
                let _ = PatBlt(mem_dc, 0, 0, w, h, BLACKNESS);
                let title_rc = RECT {
                    left: 32,
                    top: 28,
                    right: rc.right - 32,
                    bottom: 72,
                };
                draw_composited_text_in_dc(
                    st.theme,
                    mem_dc,
                    st.font_title,
                    "Explorer Glass — DirectComposition Textured Glass Sandbox",
                    &title_rc,
                    text_color,
                );

                let hud_text = format!(
                    "Backend: {backend}   |   Wallpaper: {wallpaper}   |   Desktop Icons (#147): {icons}\n\
                     Blur Radius: {blur:.1} px   |   Saturation: {sat:.2}\n\
                     Noise Pattern: {pat:?}   |   Noise Intensity: {ni:.2}\n\
                     Theme Tint: {theme}   |   1px Top Highlight: {hl}\n\
                     Geometry Syncs: {syncs} (last sync: {us} us)\n\n\
                     Sample Explorer ClearType Text:\n\
                     C:\\Users\\atabe\\Documents\\Projects\\ExplorerTags\\Cargo.toml   (4.2 KB)\n\
                     C:\\Windows\\System32\\dwmapi.dll   (180 KB — Ordinals #163/#164)\n\n\
                     Hotkeys:\n\
                     [1 / 2 / 3] FineSand / CoarseMatte / RoughFrost\n\
                     [Up / Down] Blur Radius +/- 2 px   |   [Left / Right] Noise +/- 0.02\n\
                     [T] Dark/Light Tint   |   [H] 1px Highlight   |   [A] 150ms Tint Animation\n\
                     [F] Toggle Frosted Fallback   |   [Esc] Exit",
                    backend = backend_name,
                    wallpaper = wallpaper_status,
                    icons = icons_status,
                    blur = st.config.blur_radius,
                    sat = st.config.saturation,
                    pat = st.config.noise_pattern,
                    ni = st.config.noise_intensity,
                    theme = if st.is_dark { "Dark" } else { "Light" },
                    hl = if st.config.highlight_enabled && HighlightEdge::Top != HighlightEdge::None {
                        "On"
                    } else {
                        "Off"
                    },
                    syncs = st.sync_count,
                    us = st.last_sync_us,
                );
                let body_rc = RECT {
                    left: 32,
                    top: 86,
                    right: rc.right - 32,
                    bottom: rc.bottom - 24,
                };
                draw_composited_text_in_dc(
                    st.theme,
                    mem_dc,
                    st.font_body,
                    &hud_text,
                    &body_rc,
                    muted_color,
                );
                let _ = EndBufferedPaint(hbp, true);
            }

            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_DESTROY => {
            let _ = KillTimer(hwnd, 1);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            drop(Box::from_raw(ptr));
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
