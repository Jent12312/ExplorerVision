use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};
use windows::core::{w, Interface, PCWSTR};
use windows::Win32::Foundation::{BOOL, HWND, LPARAM, LRESULT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1Device, ID2D1Factory1, D2D1_FACTORY_OPTIONS, D2D1_FACTORY_TYPE_SINGLE_THREADED,
};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL_10_0, D3D_FEATURE_LEVEL_10_1,
    D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION,
};
use windows::Win32::Graphics::DirectComposition::{
    DCompositionCreateDevice3, IDCompositionDesktopDevice,
};
use windows::Win32::Graphics::Dwm::{
    DwmExtendFrameIntoClientArea, DwmFlush, DwmSetWindowAttribute, DWMWA_EXCLUDED_FROM_PEEK,
    DWM_THUMBNAIL_PROPERTIES, DWM_TNP_OPACITY, DWM_TNP_RECTDESTINATION, DWM_TNP_VISIBLE,
};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, FindWindowW,
    GetSystemMetrics, PeekMessageW, RegisterClassW, TranslateMessage, UnregisterClassW, MSG,
    PM_REMOVE, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
    WNDCLASSW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT, WS_POPUP, WS_VISIBLE,
};

use crate::ordinals::{format_hr, DwmSharedVisualApi, E_SEH_FAULT};
use crate::version::{
    classify_os, detect_os_build, read_dwmapi_fingerprint, DwmApiFingerprint, OsBuildInfo, OsClass,
};

pub const PROBE_CACHE_SCHEMA_VERSION: u32 = 2;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind")]
pub enum DwmBackendCapability {
    Win10SharedVisual {
        update_flags: u32,
        use_unit_scale: bool,
    },
    Win11HostBackdrop,
    FallbackFrosted { reason: String },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DwmProbeReport {
    pub schema_version: u32,
    pub os: OsBuildInfo,
    pub dwmapi: DwmApiFingerprint,
    pub backend: DwmBackendCapability,
    pub seh_fault: bool,
    pub detail: String,
}

unsafe extern "system" fn probe_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: Standard fallback window procedure for the hidden probe HWND.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

fn create_dcomp_desktop_device() -> Result<IDCompositionDesktopDevice, String> {
    let levels = [
        D3D_FEATURE_LEVEL_11_1,
        D3D_FEATURE_LEVEL_11_0,
        D3D_FEATURE_LEVEL_10_1,
        D3D_FEATURE_LEVEL_10_0,
    ];
    let mut d3d_dev: Option<ID3D11Device> = None;

    // SAFETY: Creating an isolated D3D11 BGRA device (Hardware, falling back to WARP) for probe verification.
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
        // SAFETY: WARP fallback if hardware D3D11 is unavailable in headless/VM sessions.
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
            )
            .map_err(|e| format!("D3D11CreateDevice(WARP): {e}"))?;
        }
    }

    let d3d_dev = d3d_dev.ok_or_else(|| "D3D11 device was null".to_string())?;
    let dxgi_dev: IDXGIDevice = d3d_dev
        .cast()
        .map_err(|e| format!("cast IDXGIDevice: {e}"))?;

    // SAFETY: Creating a single-threaded D2D1Factory1 and D2D1Device bound to `dxgi_dev`.
    let d2d_device: ID2D1Device = unsafe {
        let factory: ID2D1Factory1 = D2D1CreateFactory(
            D2D1_FACTORY_TYPE_SINGLE_THREADED,
            Some(&D2D1_FACTORY_OPTIONS::default()),
        )
        .map_err(|e| format!("D2D1CreateFactory: {e}"))?;
        factory
            .CreateDevice(&dxgi_dev)
            .map_err(|e| format!("ID2D1Factory1::CreateDevice: {e}"))?
    };

    // SAFETY: Creating `IDCompositionDesktopDevice` from `ID2D1Device`.
    unsafe {
        DCompositionCreateDevice3(&d2d_device)
            .map_err(|e| format!("DCompositionCreateDevice3: {e}"))
    }
}

/// Executes the DWM probe directly in the current process. Intended to be invoked inside a child `--probe-dwm` process.
pub fn run_in_process_probe() -> DwmProbeReport {
    let os = detect_os_build();
    let dwmapi = read_dwmapi_fingerprint().unwrap_or(DwmApiFingerprint {
        file_size: 0,
        pe_timestamp: 0,
    });

    match classify_os(os) {
        OsClass::Unsupported => {
            return DwmProbeReport {
                schema_version: PROBE_CACHE_SCHEMA_VERSION,
                os,
                dwmapi,
                backend: DwmBackendCapability::FallbackFrosted {
                    reason: format!("Unsupported Windows build {}.{}", os.major, os.build),
                },
                seh_fault: false,
                detail: "OS build below Windows 10 1903 (18362)".to_string(),
            };
        }
        OsClass::Win11 => {
            return DwmProbeReport {
                schema_version: PROBE_CACHE_SCHEMA_VERSION,
                os,
                dwmapi,
                backend: DwmBackendCapability::Win11HostBackdrop,
                seh_fault: false,
                detail: "Windows 11+ HostBackdropBrush target".to_string(),
            };
        }
        OsClass::Win10Supported => {}
    }

    // SAFETY: Initializing STA COM for DirectComposition probe; tolerating RPC_E_CHANGED_MODE if caller initialized MTA.
    let com_hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    let need_co_uninit = com_hr.is_ok();

    let result = probe_win10_shared_visual();

    if need_co_uninit {
        // SAFETY: Matches successful `CoInitializeEx` above.
        unsafe {
            CoUninitialize();
        }
    }

    match result {
        Ok((update_flags, use_unit_scale, detail)) => DwmProbeReport {
            schema_version: PROBE_CACHE_SCHEMA_VERSION,
            os,
            dwmapi,
            backend: DwmBackendCapability::Win10SharedVisual {
                update_flags,
                use_unit_scale,
            },
            seh_fault: false,
            detail,
        },
        Err((seh_fault, reason)) => DwmProbeReport {
            schema_version: PROBE_CACHE_SCHEMA_VERSION,
            os,
            dwmapi,
            backend: DwmBackendCapability::FallbackFrosted {
                reason: reason.clone(),
            },
            seh_fault,
            detail: reason,
        },
    }
}

unsafe fn pump_probe_messages() {
    let mut msg = MSG::default();
    // SAFETY: Standard Win32 non-blocking message pump on the current thread.
    unsafe {
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

fn probe_win10_shared_visual() -> Result<(u32, bool, String), (bool, String)> {
    let api = DwmSharedVisualApi::load().map_err(|e| (false, e))?;
    let dcomp = create_dcomp_desktop_device().map_err(|e| (false, e))?;

    let class_name = w!("ExplorerGlassDwmProbeWnd");
    // SAFETY: Registering a temporary probe window class, creating an on-screen transparent tool window,
    // extending DWM frame, committing + WaitForCommitCompletion + DwmFlush, testing #164 and #147, and cleaning up.
    unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let wc = WNDCLASSW {
            lpfnWndProc: Some(probe_wnd_proc),
            hInstance: hinst.into(),
            lpszClassName: class_name,
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);

        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT,
            class_name,
            w!("Probe"),
            WS_POPUP | WS_VISIBLE,
            0,
            0,
            64,
            64,
            None,
            None,
            hinst,
            None,
        )
        .map_err(|e| (false, format!("CreateWindowExW: {e}")))?;

        let margins = MARGINS {
            cxLeftWidth: -1,
            cxRightWidth: -1,
            cyTopHeight: -1,
            cyBottomHeight: -1,
        };
        let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);
        let excluded = BOOL(1);
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_EXCLUDED_FROM_PEEK,
            &excluded as *const BOOL as *const _,
            std::mem::size_of::<BOOL>() as u32,
        );
        pump_probe_messages();
        let _ = DwmFlush();

        let outcome = (|| -> Result<(u32, bool, String), (bool, String)> {
            let target = dcomp
                .CreateTargetForHwnd(hwnd, false)
                .map_err(|e| (false, format!("CreateTargetForHwnd: {e}")))?;
            let root = dcomp
                .CreateVisual()
                .map_err(|e| (false, format!("CreateVisual: {e}")))?;
            target
                .SetRoot(&root)
                .map_err(|e| (false, format!("SetRoot: {e}")))?;

            let (shared_vis, thumb) = api.create_shared_visual(hwnd, &dcomp).map_err(|hr| {
                (
                    hr == E_SEH_FAULT,
                    format!("DwmpCreateSharedVirtualDesktopVisual(#163) failed: {}", format_hr(hr)),
                )
            })?;

            root.AddVisual(&shared_vis, false, None).map_err(|e| {
                api.unregister_thumbnail(thumb);
                (false, format!("AddVisual: {e}"))
            })?;
            dcomp.Commit().map_err(|e| {
                api.unregister_thumbnail(thumb);
                (false, format!("Initial DComposition Commit: {e}"))
            })?;
            let _ = dcomp.WaitForCommitCompletion();
            let _ = DwmFlush();
            pump_probe_messages();

            let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
            let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
            let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1);
            let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1);

            let zero_rect = RECT {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            };
            let vscreen_rect = RECT {
                left: vx,
                top: vy,
                right: vx + vw,
                bottom: vy + vh,
            };
            let unit_rect = RECT {
                left: 0,
                top: 0,
                right: 1,
                bottom: 1,
            };
            let full_rect = RECT {
                left: 0,
                top: 0,
                right: vw,
                bottom: vh,
            };
            let unit_scale = SIZE { cx: 1, cy: 1 };
            let full_size = SIZE { cx: vw, cy: vh };
            let exclude_self = [hwnd];
            let progman = FindWindowW(w!("Progman"), None).unwrap_or_default();

            struct ProbeAttempt<'a> {
                label: &'a str,
                inc: &'a [HWND],
                excl: &'a [HWND],
                src: RECT,
                dst: SIZE,
                flags: u32,
                unit: bool,
            }

            let attempts = [
                ProbeAttempt {
                    label: "7-arg full_rect + full_size + exclude",
                    inc: &[],
                    excl: &exclude_self,
                    src: full_rect,
                    dst: full_size,
                    flags: u32::MAX,
                    unit: false,
                },
                ProbeAttempt {
                    label: "7-arg vscreen + full_size + exclude",
                    inc: &[],
                    excl: &exclude_self,
                    src: vscreen_rect,
                    dst: full_size,
                    flags: u32::MAX,
                    unit: false,
                },
                ProbeAttempt {
                    label: "8-arg flags=1 full_rect + full_size + exclude",
                    inc: &[],
                    excl: &exclude_self,
                    src: full_rect,
                    dst: full_size,
                    flags: 1,
                    unit: false,
                },
                ProbeAttempt {
                    label: "7-arg full_rect + unit_scale + exclude",
                    inc: &[],
                    excl: &exclude_self,
                    src: full_rect,
                    dst: unit_scale,
                    flags: u32::MAX,
                    unit: true,
                },
            ];
            let _ = (zero_rect, unit_rect);

            let mut matched: Option<(u32, bool, &str)> = None;
            let mut errs = Vec::new();
            for a in attempts {
                match api.update_shared_visual(thumb, a.inc, a.excl, a.src, a.dst, a.flags) {
                    Ok(()) => {
                        matched = Some((a.flags, a.unit, a.label));
                        break;
                    }
                    Err(hr) => {
                        if hr == E_SEH_FAULT {
                            api.unregister_thumbnail(thumb);
                            return Err((
                                true,
                                format!("DwmpUpdateSharedVirtualDesktopVisual(#164) SEH fault on {}: {}", a.label, format_hr(hr)),
                            ));
                        }
                        errs.push(format!("{}: {}", a.label, format_hr(hr)));
                    }
                }
            }

            let Some((working_flags, use_unit_scale, winning_label)) = matched else {
                api.unregister_thumbnail(thumb);

                // Diagnostic #147 probe when #164 fails all cases.
                let diag_147 = if !progman.0.is_null() {
                    let props = DWM_THUMBNAIL_PROPERTIES {
                        dwFlags: DWM_TNP_VISIBLE | DWM_TNP_RECTDESTINATION | DWM_TNP_OPACITY,
                        rcDestination: full_rect,
                        opacity: 255,
                        fVisible: true.into(),
                        ..Default::default()
                    };
                    match api.create_single_thumbnail_visual(hwnd, progman, 2, &props, &dcomp) {
                        Ok((_vis147, t147)) => {
                            api.unregister_thumbnail(t147);
                            "diag #147(Progman, flags=2): OK".to_string()
                        }
                        Err(hr147) => format!("diag #147(Progman, flags=2): {}", format_hr(hr147)),
                    }
                } else {
                    "diag #147: Progman not found".to_string()
                };

                return Err((
                    false,
                    format!(
                        "DwmpUpdateSharedVirtualDesktopVisual(#164) failed: {}; {}",
                        errs.join("; "),
                        diag_147
                    ),
                ));
            };

            dcomp.Commit().map_err(|e| {
                api.unregister_thumbnail(thumb);
                (false, format!("Post-update DComposition Commit: {e}"))
            })?;

            let _ = root.RemoveAllVisuals();
            let _ = target.SetRoot(None);
            let _ = dcomp.Commit();
            api.unregister_thumbnail(thumb);

            Ok((
                working_flags,
                use_unit_scale,
                format!("Ordinals #163/#164 verified via [{winning_label}]"),
            ))
        })();

        let _ = DestroyWindow(hwnd);
        let _ = UnregisterClassW(PCWSTR(class_name.as_ptr()), hinst);
        outcome
    }
}

pub fn probe_cache_path(cache_dir: &Path) -> PathBuf {
    cache_dir.join("dwm_probe_cache.json")
}

pub fn load_cached_probe(
    cache_dir: &Path,
    expected_os: &OsBuildInfo,
    expected_fp: &DwmApiFingerprint,
) -> Option<DwmProbeReport> {
    let text = fs::read_to_string(probe_cache_path(cache_dir)).ok()?;
    let report: DwmProbeReport = serde_json::from_str(&text).ok()?;
    if report.schema_version != PROBE_CACHE_SCHEMA_VERSION {
        return None;
    }
    if &report.os != expected_os || &report.dwmapi != expected_fp {
        return None;
    }
    Some(report)
}

pub fn save_cached_probe(cache_dir: &Path, report: &DwmProbeReport) -> Result<(), String> {
    fs::create_dir_all(cache_dir).map_err(|e| format!("create_dir_all: {e}"))?;
    let json = serde_json::to_string_pretty(report).map_err(|e| e.to_string())?;
    let target = probe_cache_path(cache_dir);
    let tmp = cache_dir.join("dwm_probe_cache.json.tmp");
    fs::write(&tmp, json.as_bytes()).map_err(|e| format!("write tmp cache: {e}"))?;
    fs::rename(&tmp, &target).map_err(|e| format!("rename cache: {e}"))
}

/// Spawns an isolated child process (`<probe_exe> --probe-dwm`) to verify private DWM ordinals safely.
pub fn run_isolated_probe_via_exe(probe_exe: &Path, flag: &str) -> Result<DwmProbeReport, String> {
    let output = Command::new(probe_exe)
        .arg(flag)
        .output()
        .map_err(|e| format!("spawn {}: {e}", probe_exe.display()))?;

    let stdout = String::from_utf8_lossy(&output.stdout);
    serde_json::from_str::<DwmProbeReport>(stdout.trim()).map_err(|e| {
        let stderr = String::from_utf8_lossy(&output.stderr);
        format!(
            "probe exit={} parse={e}; stdout={}; stderr={}",
            output.status,
            stdout.trim(),
            stderr.trim()
        )
    })
}

pub fn should_cache_probe_report(report: &DwmProbeReport) -> bool {
    match report.backend {
        DwmBackendCapability::Win10SharedVisual { .. }
        | DwmBackendCapability::Win11HostBackdrop => true,
        DwmBackendCapability::FallbackFrosted { .. } => {
            report.seh_fault || classify_os(report.os) == OsClass::Unsupported
        }
    }
}

/// Loads cached probe result if OS build/UBR and `dwmapi.dll` fingerprint match; otherwise runs child `--probe-dwm`.
pub fn run_or_load_cached_probe(probe_exe: &Path, cache_dir: &Path) -> DwmProbeReport {
    let os = detect_os_build();
    let dwmapi = read_dwmapi_fingerprint().unwrap_or(DwmApiFingerprint {
        file_size: 0,
        pe_timestamp: 0,
    });

    if let Some(cached) = load_cached_probe(cache_dir, &os, &dwmapi) {
        return cached;
    }

    let report = match run_isolated_probe_via_exe(probe_exe, "--probe-dwm") {
        Ok(rep) => rep,
        Err(err) => DwmProbeReport {
            schema_version: PROBE_CACHE_SCHEMA_VERSION,
            os,
            dwmapi,
            backend: DwmBackendCapability::FallbackFrosted {
                reason: format!("Child probe failed: {err}"),
            },
            seh_fault: false,
            detail: err,
        },
    };

    if should_cache_probe_report(&report) {
        let _ = save_cached_probe(cache_dir, &report);
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_probe_cache_invalidates_on_dwmapi_change() {
        let dir = tempfile::tempdir().expect("tempdir");
        let os = OsBuildInfo {
            major: 10,
            minor: 0,
            build: 19045,
            ubr: 5371,
        };
        let fp = DwmApiFingerprint {
            file_size: 180_000,
            pe_timestamp: 0x6700_1234,
        };
        let report = DwmProbeReport {
            schema_version: PROBE_CACHE_SCHEMA_VERSION,
            os,
            dwmapi: fp,
            backend: DwmBackendCapability::Win10SharedVisual {
                update_flags: u32::MAX,
                use_unit_scale: true,
            },
            seh_fault: false,
            detail: "ok".to_string(),
        };

        save_cached_probe(dir.path(), &report).expect("save cache");
        assert!(load_cached_probe(dir.path(), &os, &fp).is_some());

        let changed_fp = DwmApiFingerprint {
            pe_timestamp: 0x6700_9999,
            ..fp
        };
        assert!(load_cached_probe(dir.path(), &os, &changed_fp).is_none());

        let changed_ubr = OsBuildInfo { ubr: 5400, ..os };
        assert!(load_cached_probe(dir.path(), &changed_ubr, &fp).is_none());
    }

    #[test]
    fn test_non_seh_fallback_is_not_cached_on_supported_os() {
        let os = OsBuildInfo {
            major: 10,
            minor: 0,
            build: 19045,
            ubr: 5371,
        };
        let fp = DwmApiFingerprint {
            file_size: 169_072,
            pe_timestamp: 3_028_251_131,
        };
        let fallback = DwmProbeReport {
            schema_version: PROBE_CACHE_SCHEMA_VERSION,
            os,
            dwmapi: fp,
            backend: DwmBackendCapability::FallbackFrosted {
                reason: "isolated desktop".to_string(),
            },
            seh_fault: false,
            detail: "isolated".to_string(),
        };
        assert!(!should_cache_probe_report(&fallback));

        let seh_fail = DwmProbeReport {
            seh_fault: true,
            ..fallback.clone()
        };
        assert!(should_cache_probe_report(&seh_fail));
    }
}
