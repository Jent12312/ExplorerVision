use std::collections::HashMap;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use explorer_glass_core::GlassConfig;
use explorer_glass_dwm::DwmBackendCapability;
use serde::{Deserialize, Serialize};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
};
use windows::Win32::System::Memory::{
    CreateFileMappingW, MapViewOfFile, OpenFileMappingW, UnmapViewOfFile, FILE_MAP_ALL_ACCESS,
    FILE_MAP_READ, MEMORY_MAPPED_VIEW_ADDRESS, PAGE_READWRITE,
};
use windows::Win32::System::Threading::{
    CreateEventW, OpenEventW, SetEvent, WaitForSingleObject, EVENT_MODIFY_STATE, SYNCHRONIZATION_ACCESS_RIGHTS,
};

use crate::storage_lock::{atomic_write_bytes, NamedMutexGuard};
use crate::tags_store::TagsStore;

pub const GLASS_CONFIG_FILE: &str = "glass_config.json";
pub const GLASS_SHM_NAME: &str = "Local\\ExplorerGlassConfigV1";
pub const GLASS_EVENT_NAME: &str = "Local\\ExplorerGlassConfigChanged";
pub const GLASS_SHM_CAPACITY: usize = 65_536;

pub const GLASS_UWP_SHM_NAME: &str = "Local\\ExplorerTagsGlassUwpShm_v2";
pub const GLASS_UWP_CONFIG_HEADER_BYTES: usize = 64;
pub const GLASS_UWP_SHM_MAGIC: u32 = 0x3155_4745; // "EGU1"
pub const GLASS_UWP_SHM_VERSION: u32 = 2;
// Keep the v2 mapping size and report offsets for existing tray installations.
pub const GLASS_UWP_SHM_TOTAL_BYTES: usize = 512 * 1024;
pub const GLASS_UWP_TARGET_START: u32 = 1;
pub const GLASS_UWP_TARGET_SEARCH: u32 = 2;
pub const GLASS_UWP_CLIP_APPLIED: u32 = 1 << 0;
pub const GLASS_UWP_CLIP_FAILED: u32 = 1 << 1;

pub const FX_SHM_NAME: &str = "Local\\ExplorerTagsFxShmV1";
pub const FX_EVENT_NAME: &str = "Local\\ExplorerTagsFxChanged";
const FX_SHM_MAGIC: u32 = 0x3158_4645; // "EFX1"
const FX_SHM_VERSION: u32 = 1;
const FX_SHM_CAPACITY: usize = 64;

/// 48-byte seqlock-protected surface geometry report written by `ExplorerGlassUwp.dll`
/// and read by `explorer.exe` to position companion `#163/#164` backdrops.
#[repr(C, packed)]
#[derive(Debug, Clone, Copy, Default)]
pub struct GlassUwpSurfaceReport {
    pub seq: u64,
    pub core_hwnd: u64,
    pub pid: u32,
    pub visible: u32,
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
    pub clip_flags: u32,
    pub clipped_radius_tenths: u32,
}

const _: () = assert!(std::mem::size_of::<GlassUwpSurfaceReport>() == 48);

/// Binary 256-byte shared-memory config mirrored byte-for-byte with `uwp_shared.h`.
#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct GlassUwpSharedConfig {
    pub magic: u32,
    pub version: u32,
    pub seq: u64,
    pub enabled_global: u8,
    pub enabled_start: u8,
    pub enabled_search: u8,
    pub kill_switch: u8,
    pub is_dark: u8,
    pub noise_pattern: u8,
    pub highlight_enabled: u8,
    pub dwm_use_unit_scale: u8,
    pub dwm_update_flags: u32,
    pub blur_radius: f32,
    pub saturation: f32,
    pub noise_intensity: f32,
    pub highlight_opacity: f32,
    pub corner_radius: f32,
    pub tint_r: u8,
    pub tint_g: u8,
    pub tint_b: u8,
    pub _pad0: u8,
    pub tint_opacity: f32,
    pub diag_enabled: u8,
    pub _hdr_pad: [u8; 7],
    pub start_report: GlassUwpSurfaceReport,
    pub search_report: GlassUwpSurfaceReport,
    pub _legacy: [u8; 64],
    pub start_backdrop: u64,
    pub search_backdrop: u64,
    pub _reserved: [u8; 16],
}

const _: () = assert!(std::mem::size_of::<GlassUwpSharedConfig>() == 256);

#[repr(C)]
#[derive(Clone, Copy)]
pub struct GlassUwpInitParams {
    pub shm_handle: u64,
    pub event_handle: u64,
    pub target_kind: u32,
    pub _pad: u32,
}

impl GlassUwpSharedConfig {
    pub fn from_payload(payload: &GlassLivePayload, is_dark: bool, seq: u64) -> Self {
        let cfg = payload.config.clamped();
        let tint = if is_dark { cfg.dark_tint } else { cfg.light_tint };
        let noise_pat = match cfg.noise_pattern {
            explorer_glass_core::NoisePattern::FineSand => 0,
            explorer_glass_core::NoisePattern::CoarseMatte => 1,
            explorer_glass_core::NoisePattern::RoughFrost => 2,
        };
        let (dwm_flags, dwm_unit) = match payload.capability {
            DwmBackendCapability::Win10SharedVisual {
                update_flags,
                use_unit_scale,
            } => (update_flags, u8::from(use_unit_scale)),
            _ => (u32::MAX, 0),
        };
        Self {
            magic: GLASS_UWP_SHM_MAGIC,
            version: GLASS_UWP_SHM_VERSION,
            seq,
            enabled_global: u8::from(cfg.mode == explorer_glass_core::ExplorerBackdropMode::Glass),
            enabled_start: u8::from(cfg.shell_surfaces.start_menu),
            enabled_search: u8::from(cfg.shell_surfaces.search),
            kill_switch: u8::from(payload.kill_switch),
            is_dark: u8::from(is_dark),
            noise_pattern: noise_pat,
            highlight_enabled: u8::from(cfg.highlight_enabled),
            dwm_use_unit_scale: dwm_unit,
            dwm_update_flags: dwm_flags,
            blur_radius: cfg.blur_radius,
            saturation: cfg.saturation,
            noise_intensity: cfg.noise_intensity,
            highlight_opacity: cfg.highlight_opacity,
            corner_radius: cfg.corner_radius,
            tint_r: tint.r,
            tint_g: tint.g,
            tint_b: tint.b,
            _pad0: 0,
            tint_opacity: tint.opacity,
            diag_enabled: u8::from(payload.diag_seq != 0),
            _hdr_pad: [0u8; 7],
            start_report: GlassUwpSurfaceReport::default(),
            search_report: GlassUwpSurfaceReport::default(),
            _legacy: [0; 64],
            start_backdrop: 0,
            search_backdrop: 0,
            _reserved: [0; 16],
        }
    }
}

struct UwpShmPublisher {
    mapping: HANDLE,
    view: MEMORY_MAPPED_VIEW_ADDRESS,
    event: HANDLE,
    rev: u64,
}

// SAFETY: UwpShmPublisher holds Win32 kernel handles and a mapped memory view synchronized by a Mutex.
unsafe impl Send for UwpShmPublisher {}

impl UwpShmPublisher {
    fn create_named() -> std::io::Result<Self> {
        let cap = GLASS_UWP_SHM_TOTAL_BYTES;
        let shm_w = to_wide_null(GLASS_UWP_SHM_NAME);
        // SAFETY: Creating/opening a named pagefile-backed section so `explorer.exe` can read
        // surface reports by name while `explorer-tags-tray.exe` duplicates the handle into AppContainers.
        let (mapping, already_exists) = unsafe {
            let h = CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                None,
                PAGE_READWRITE,
                0,
                cap as u32,
                PCWSTR(shm_w.as_ptr()),
            )
            .map_err(|e| std::io::Error::other(format!("UWP CreateFileMappingW failed: {e}")))?;
            let existed = GetLastError() == ERROR_ALREADY_EXISTS;
            (h, existed)
        };

        // SAFETY: mapping is a valid HANDLE returned by CreateFileMappingW.
        let view = unsafe { MapViewOfFile(mapping, FILE_MAP_ALL_ACCESS, 0, 0, cap) };
        if view.Value.is_null() {
            // SAFETY: Close mapping handle on error.
            unsafe {
                let _ = CloseHandle(mapping);
            }
            return Err(std::io::Error::last_os_error());
        }

        if !already_exists {
            // SAFETY: Newly created 256-byte section is exclusively zero-initialized before first publish.
            unsafe {
                std::ptr::write_bytes(view.Value as *mut u8, 0, cap);
            }
        }

        // SAFETY: Creating an unnamed auto-reset event (duplicated directly into AppContainer PIDs).
        let event = unsafe { CreateEventW(None, false, false, PCWSTR::null()) }.map_err(|e| {
            // SAFETY: Clean up view and mapping on error.
            unsafe {
                let _ = UnmapViewOfFile(view);
                let _ = CloseHandle(mapping);
            }
            std::io::Error::other(format!("UWP CreateEventW failed: {e}"))
        })?;

        Ok(Self {
            mapping,
            view,
            event,
            rev: 0,
        })
    }

    fn publish(&mut self, payload: &GlassLivePayload, is_dark: bool) {
        self.rev = self.rev.saturating_add(1);
        let odd_seq = self.rev.saturating_mul(2).saturating_sub(1);
        let even_seq = self.rev.saturating_mul(2);
        let snap = GlassUwpSharedConfig::from_payload(payload, is_dark, odd_seq);

        // SAFETY: `view.Value` points to at least 256 writable bytes; offset 8 is 8-byte aligned.
        // Only the 64-byte config header is written so UWP surface report slots (`64..160`) stay untouched.
        unsafe {
            let base = self.view.Value as *mut u8;
            let seq_atomic = &*(base.add(8) as *const AtomicU64);
            seq_atomic.store(odd_seq, Ordering::Release);
            std::sync::atomic::fence(Ordering::SeqCst);
            std::ptr::copy_nonoverlapping(
                &snap as *const GlassUwpSharedConfig as *const u8,
                base,
                GLASS_UWP_CONFIG_HEADER_BYTES,
            );
            std::sync::atomic::fence(Ordering::SeqCst);
            seq_atomic.store(even_seq, Ordering::Release);
            let _ = SetEvent(self.event);
        }
    }
}

impl Drop for UwpShmPublisher {
    fn drop(&mut self) {
        // SAFETY: view, mapping, and event are valid Win32 handles owned by UwpShmPublisher.
        unsafe {
            let _ = UnmapViewOfFile(self.view);
            let _ = CloseHandle(self.mapping);
            let _ = CloseHandle(self.event);
        }
    }
}

static UWP_PUBLISHER: OnceLock<Mutex<UwpShmPublisher>> = OnceLock::new();

pub fn publish_uwp_glass_state(payload: &GlassLivePayload, is_dark: bool) {
    let lock = match UWP_PUBLISHER.get() {
        Some(l) => l,
        None => {
            if let Ok(pub_) = UwpShmPublisher::create_named() {
                let _ = UWP_PUBLISHER.set(Mutex::new(pub_));
            }
            match UWP_PUBLISHER.get() {
                Some(l) => l,
                None => return,
            }
        }
    };
    if let Ok(mut guard) = lock.lock() {
        guard.publish(payload, is_dark);
    }
}

/// Returns raw `(mapping_handle, event_handle)` for `DuplicateHandle` into AppContainer UWP hosts.
pub fn get_uwp_shm_handles() -> Option<(HANDLE, HANDLE)> {
    if UWP_PUBLISHER.get().is_none() {
        if let Ok(pub_) = UwpShmPublisher::create_named() {
            let _ = UWP_PUBLISHER.set(Mutex::new(pub_));
        }
    }
    let lock = UWP_PUBLISHER.get()?;
    let guard = lock.lock().ok()?;
    Some((guard.mapping, guard.event))
}

struct UwpShmReader {
    mapping: HANDLE,
    view: MEMORY_MAPPED_VIEW_ADDRESS,
    writable: bool,
}

// SAFETY: UwpShmReader holds a mapping handle and 512 KB view synchronized by a Mutex.
unsafe impl Send for UwpShmReader {}

impl Drop for UwpShmReader {
    fn drop(&mut self) {
        // SAFETY: view and mapping are valid Win32 handles owned by UwpShmReader.
        unsafe {
            let _ = UnmapViewOfFile(self.view);
            let _ = CloseHandle(self.mapping);
        }
    }
}

static UWP_READER: OnceLock<Mutex<Option<UwpShmReader>>> = OnceLock::new();

fn ensure_uwp_reader(guard: &mut Option<UwpShmReader>) -> Option<&UwpShmReader> {
    if guard.is_none() {
        let shm_w = to_wide_null(GLASS_UWP_SHM_NAME);
        // SAFETY: Opening existing named 512 KB shared-memory section with read-write access
        // (falling back to read-only if restricted) and mapping its view.
        unsafe {
            let (mapping, writable) =
                match OpenFileMappingW(FILE_MAP_ALL_ACCESS.0, false, PCWSTR(shm_w.as_ptr())) {
                    Ok(h) => (h, true),
                    Err(_) => {
                        let Ok(h) = OpenFileMappingW(FILE_MAP_READ.0, false, PCWSTR(shm_w.as_ptr()))
                        else {
                            return None;
                        };
                        (h, false)
                    }
                };
            let access = if writable {
                FILE_MAP_ALL_ACCESS
            } else {
                FILE_MAP_READ
            };
            let view = MapViewOfFile(mapping, access, 0, 0, GLASS_UWP_SHM_TOTAL_BYTES);
            if view.Value.is_null() {
                let _ = CloseHandle(mapping);
                return None;
            }
            *guard = Some(UwpShmReader {
                mapping,
                view,
                writable,
            });
        }
    }
    guard.as_ref()
}

fn read_report_seqlock(ptr: *const GlassUwpSurfaceReport) -> GlassUwpSurfaceReport {
    // SAFETY: `ptr` points to a 48-byte report slot inside the mapped 512 KB SHM view;
    // offset 0 of each slot (`64`, `112`) is 8-byte aligned for atomic `seq` loads.
    unsafe {
        let base = ptr as *const u8;
        let seq_atomic = &*(base as *const AtomicU64);
        for _ in 0..6 {
            let s1 = seq_atomic.load(Ordering::Acquire);
            if s1 == 0 || (s1 & 1) != 0 {
                std::hint::spin_loop();
                continue;
            }
            let tmp = std::ptr::read_unaligned(ptr);
            std::sync::atomic::fence(Ordering::Acquire);
            let s2 = seq_atomic.load(Ordering::Acquire);
            if s1 == s2 {
                return tmp;
            }
        }
        GlassUwpSurfaceReport::default()
    }
}

/// Reads `(start_report, search_report)` from the named UWP glass shared-memory mapping.
pub fn read_uwp_surface_reports() -> Option<(GlassUwpSurfaceReport, GlassUwpSurfaceReport)> {
    let lock = UWP_READER.get_or_init(|| Mutex::new(None));
    let mut guard = lock.lock().ok()?;
    let reader = ensure_uwp_reader(&mut guard)?;
    // SAFETY: `reader.view.Value` is a valid 512 KB mapped view; report slots lie at offsets 64 and 112.
    let (start_rep, search_rep) = unsafe {
        let base = reader.view.Value as *const u8;
        let start_ptr = base.add(GLASS_UWP_CONFIG_HEADER_BYTES) as *const GlassUwpSurfaceReport;
        let search_ptr = start_ptr.add(1);
        (
            read_report_seqlock(start_ptr),
            read_report_seqlock(search_ptr),
        )
    };
    Some((start_rep, search_rep))
}

/// Report the actual visible companion HWND. XAML keeps its own background
/// until the first composited frame is ready. Only the event thread writes here.
pub fn publish_uwp_backdrops(start: u64, search: u64) -> (bool, bool) {
    let Some(mut guard) = UWP_READER.get().and_then(|lock| lock.lock().ok()) else {
        return (false, false);
    };
    let Some(reader) = guard.as_mut().filter(|r| r.writable) else {
        return (false, false);
    };
    let update = |offset: usize, hwnd: u64| {
        // SAFETY: Both offsets are 8-byte aligned, inside the writable v2 header.
        let slot = unsafe { &*((reader.view.Value as *const u8).add(offset) as *const AtomicU64) };
        if slot.load(Ordering::Acquire) == hwnd {
            return false;
        }
        slot.store(hwnd, Ordering::Release);
        true
    };
    (
        update(std::mem::offset_of!(GlassUwpSharedConfig, start_backdrop), start),
        update(std::mem::offset_of!(GlassUwpSharedConfig, search_backdrop), search),
    )
}

const GLASS_SHM_MAGIC: u32 = 0x474C_5331; // "GLS1"
const GLASS_SHM_VERSION: u32 = 1;
const GLASS_SHM_HEADER_SIZE: usize = 24;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct GlassLivePayload {
    pub revision: u64,
    pub kill_switch: bool,
    pub diag_seq: u64,
    pub preview_taskbar_state: Option<u8>,
    pub config: GlassConfig,
    pub capability: DwmBackendCapability,
}

impl Default for GlassLivePayload {
    fn default() -> Self {
        Self {
            revision: 0,
            kill_switch: false,
            diag_seq: 0,
            preview_taskbar_state: None,
            config: GlassConfig::default(),
            capability: DwmBackendCapability::FallbackFrosted {
                reason: "not probed yet".to_string(),
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct GlassShmSnapshot {
    pub revision: u64,
    pub payload: GlassLivePayload,
}

fn to_wide_null(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
}

pub fn glass_config_path() -> PathBuf {
    TagsStore::app_data_dir().join(GLASS_CONFIG_FILE)
}

pub fn load_glass_config_from(path: &Path) -> GlassConfig {
    let Ok(bytes) = std::fs::read(path) else {
        return GlassConfig::default();
    };
    serde_json::from_slice::<GlassConfig>(&bytes)
        .map(|cfg| cfg.clamped())
        .unwrap_or_default()
}

pub fn load_glass_config() -> GlassConfig {
    load_glass_config_from(&glass_config_path())
}

pub fn save_glass_config_to(path: &Path, config: &GlassConfig) -> std::io::Result<()> {
    let clamped = config.clamped();
    let json = serde_json::to_vec_pretty(&clamped)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    let _guard = NamedMutexGuard::acquire("Local\\ExplorerTagsGlassConfigLock", 2500);
    atomic_write_bytes(path, &json).map_err(std::io::Error::other)
}

pub fn save_glass_config(config: &GlassConfig) -> std::io::Result<()> {
    save_glass_config_to(&glass_config_path(), config)
}

struct ShmPublisher {
    mapping: HANDLE,
    view: MEMORY_MAPPED_VIEW_ADDRESS,
    event: HANDLE,
}

// SAFETY: ShmPublisher holds Win32 kernel HANDLEs and a mapped memory view that are
// valid across threads within the same process when synchronized by a Mutex.
unsafe impl Send for ShmPublisher {}

impl ShmPublisher {
    fn create_or_open(shm_name: &str, event_name: &str) -> std::io::Result<Self> {
        let shm_w = to_wide_null(shm_name);
        let evt_w = to_wide_null(event_name);

        // SAFETY: CreateFileMappingW with INVALID_HANDLE_VALUE creates/opens a named
        // pagefile-backed shared memory region of fixed capacity GLASS_SHM_CAPACITY.
        let mapping = unsafe {
            CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                None,
                PAGE_READWRITE,
                0,
                GLASS_SHM_CAPACITY as u32,
                PCWSTR(shm_w.as_ptr()),
            )
        }
        .map_err(|e| std::io::Error::other(format!("CreateFileMappingW failed: {e}")))?;

        // SAFETY: mapping is a valid HANDLE returned by CreateFileMappingW.
        let view = unsafe { MapViewOfFile(mapping, FILE_MAP_ALL_ACCESS, 0, 0, GLASS_SHM_CAPACITY) };
        if view.Value.is_null() {
            // SAFETY: mapping is valid and must be closed on error.
            unsafe {
                let _ = CloseHandle(mapping);
            }
            return Err(std::io::Error::last_os_error());
        }

        // SAFETY: CreateEventW creates/opens a named auto-reset event for change notifications.
        let event = unsafe { CreateEventW(None, false, false, PCWSTR(evt_w.as_ptr())) }
            .map_err(|e| {
                // SAFETY: view and mapping are valid and cleaned up on failure.
                unsafe {
                    let _ = UnmapViewOfFile(view);
                    let _ = CloseHandle(mapping);
                }
                std::io::Error::other(format!("CreateEventW failed: {e}"))
            })?;

        Ok(Self {
            mapping,
            view,
            event,
        })
    }

    fn publish(&self, payload: &GlassLivePayload) -> std::io::Result<u64> {
        let mut live = payload.clone();
        live.config = live.config.clamped();

        // SAFETY: view.Value points to at least GLASS_SHM_CAPACITY writable bytes.
        let buf = unsafe {
            std::slice::from_raw_parts_mut(self.view.Value as *mut u8, GLASS_SHM_CAPACITY)
        };

        // SAFETY: offset 8 in GLASS_SHM_HEADER_SIZE is 8-byte aligned (base of MapViewOfFile
        // is 64KB page-aligned).
        let seq_atomic = unsafe { &*(buf.as_ptr().add(8) as *const AtomicU64) };
        let current_seq = seq_atomic.load(Ordering::Acquire);
        let current_rev = current_seq / 2;
        let next_rev = if live.revision > current_rev {
            live.revision
        } else {
            current_rev.saturating_add(1)
        };
        live.revision = next_rev;

        let json = serde_json::to_vec(&live)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        if json.len() > GLASS_SHM_CAPACITY - GLASS_SHM_HEADER_SIZE {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "glass payload exceeds shared memory capacity",
            ));
        }

        let odd_seq = next_rev.saturating_mul(2).saturating_sub(1);
        let even_seq = next_rev.saturating_mul(2);

        seq_atomic.store(odd_seq, Ordering::Release);
        std::sync::atomic::fence(Ordering::SeqCst);

        buf[0..4].copy_from_slice(&GLASS_SHM_MAGIC.to_le_bytes());
        buf[4..8].copy_from_slice(&GLASS_SHM_VERSION.to_le_bytes());
        buf[16..20].copy_from_slice(&(json.len() as u32).to_le_bytes());
        buf[20..24].copy_from_slice(&0u32.to_le_bytes());
        buf[GLASS_SHM_HEADER_SIZE..GLASS_SHM_HEADER_SIZE + json.len()].copy_from_slice(&json);

        std::sync::atomic::fence(Ordering::SeqCst);
        seq_atomic.store(even_seq, Ordering::Release);

        // SAFETY: self.event is a valid kernel event HANDLE.
        unsafe {
            let _ = SetEvent(self.event);
        }

        Ok(next_rev)
    }
}

impl Drop for ShmPublisher {
    fn drop(&mut self) {
        // SAFETY: view, mapping, and event are valid Win32 handles owned by ShmPublisher.
        unsafe {
            let _ = UnmapViewOfFile(self.view);
            let _ = CloseHandle(self.mapping);
            let _ = CloseHandle(self.event);
        }
    }
}

static PUBLISHERS: OnceLock<Mutex<HashMap<(String, String), ShmPublisher>>> = OnceLock::new();

pub fn publish_glass_state_on(
    shm_name: &str,
    event_name: &str,
    payload: &GlassLivePayload,
) -> std::io::Result<u64> {
    let map = PUBLISHERS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = map
        .lock()
        .map_err(|_| std::io::Error::other("glass publisher lock poisoned"))?;
    let key = (shm_name.to_string(), event_name.to_string());
    if !guard.contains_key(&key) {
        let publisher = ShmPublisher::create_or_open(shm_name, event_name)?;
        guard.insert(key.clone(), publisher);
    }
    guard
        .get(&key)
        .expect("publisher inserted")
        .publish(payload)
}

pub fn publish_glass_state(payload: &GlassLivePayload) -> std::io::Result<u64> {
    let is_dark = crate::theme::detect_system_theme("auto").is_dark;
    publish_uwp_glass_state(payload, is_dark);
    publish_glass_state_on(GLASS_SHM_NAME, GLASS_EVENT_NAME, payload)
}

pub fn read_glass_shm_snapshot_from(shm_name: &str) -> Option<GlassShmSnapshot> {
    let shm_w = to_wide_null(shm_name);
    // SAFETY: OpenFileMappingW opens an existing named shared memory section for read-only access.
    let mapping = unsafe { OpenFileMappingW(FILE_MAP_READ.0, false, PCWSTR(shm_w.as_ptr())) }.ok()?;
    // SAFETY: mapping is a valid read-only file mapping handle.
    let view = unsafe { MapViewOfFile(mapping, FILE_MAP_READ, 0, 0, GLASS_SHM_CAPACITY) };
    if view.Value.is_null() {
        // SAFETY: mapping is valid and closed on failure.
        unsafe {
            let _ = CloseHandle(mapping);
        }
        return None;
    }

    let mut result = None;
    // SAFETY: view.Value is a valid read-only mapping of GLASS_SHM_CAPACITY bytes.
    let buf = unsafe { std::slice::from_raw_parts(view.Value as *const u8, GLASS_SHM_CAPACITY) };
    // SAFETY: offset 8 is 8-byte aligned (base is 64KB aligned).
    let seq_atomic = unsafe { &*(buf.as_ptr().add(8) as *const AtomicU64) };

    for _attempt in 0..4 {
        let seq1 = seq_atomic.load(Ordering::Acquire);
        if seq1 == 0 || seq1 % 2 != 0 {
            std::hint::spin_loop();
            continue;
        }
        let magic = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]);
        let version = u32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]);
        let len = u32::from_le_bytes([buf[16], buf[17], buf[18], buf[19]]) as usize;
        if magic != GLASS_SHM_MAGIC
            || version != GLASS_SHM_VERSION
            || len == 0
            || len > GLASS_SHM_CAPACITY - GLASS_SHM_HEADER_SIZE
        {
            break;
        }
        let payload_copy = buf[GLASS_SHM_HEADER_SIZE..GLASS_SHM_HEADER_SIZE + len].to_vec();
        std::sync::atomic::fence(Ordering::Acquire);
        let seq2 = seq_atomic.load(Ordering::Acquire);
        if seq1 == seq2 {
            if let Ok(mut payload) = serde_json::from_slice::<GlassLivePayload>(&payload_copy) {
                payload.config = payload.config.clamped();
                result = Some(GlassShmSnapshot {
                    revision: payload.revision,
                    payload,
                });
            }
            break;
        }
    }

    // SAFETY: view and mapping are valid handles opened in this function.
    unsafe {
        let _ = UnmapViewOfFile(view);
        let _ = CloseHandle(mapping);
    }

    result
}

pub fn read_glass_shm_snapshot() -> Option<GlassShmSnapshot> {
    read_glass_shm_snapshot_from(GLASS_SHM_NAME)
}

pub fn wait_for_glass_update_on(event_name: &str, timeout_ms: u32) -> bool {
    let evt_w = to_wide_null(event_name);
    // SYNCHRONIZE (0x0010_0000) | EVENT_MODIFY_STATE
    let access = SYNCHRONIZATION_ACCESS_RIGHTS(0x0010_0000 | EVENT_MODIFY_STATE.0);
    // SAFETY: OpenEventW opens an existing named event handle if available.
    let Ok(event) = (unsafe { OpenEventW(access, false, PCWSTR(evt_w.as_ptr())) }) else {
        std::thread::sleep(std::time::Duration::from_millis(timeout_ms.min(250) as u64));
        return false;
    };

    // SAFETY: event is a valid Win32 event HANDLE.
    let signaled = unsafe { WaitForSingleObject(event, timeout_ms) == WAIT_OBJECT_0 };
    // SAFETY: event handle must be closed after waiting.
    unsafe {
        let _ = CloseHandle(event);
    }
    signaled
}

pub fn wait_for_glass_update(timeout_ms: u32) -> bool {
    wait_for_glass_update_on(GLASS_EVENT_NAME, timeout_ms)
}

struct FxShmPublisher {
    mapping: HANDLE,
    view: MEMORY_MAPPED_VIEW_ADDRESS,
    event: HANDLE,
}

// SAFETY: `FxShmPublisher` owns Win32 kernel handles and a 64-byte mapped view guarded by a `Mutex`.
unsafe impl Send for FxShmPublisher {}

impl FxShmPublisher {
    fn create_or_open(shm_name: &str, event_name: &str) -> std::io::Result<Self> {
        let shm_w = to_wide_null(shm_name);
        let evt_w = to_wide_null(event_name);

        // SAFETY: Creating/opening a 64-byte pagefile-backed shared memory section for FX settings.
        let mapping = unsafe {
            CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                None,
                PAGE_READWRITE,
                0,
                FX_SHM_CAPACITY as u32,
                PCWSTR(shm_w.as_ptr()),
            )
        }
        .map_err(|e| std::io::Error::other(format!("FX CreateFileMappingW failed: {e}")))?;

        // SAFETY: `mapping` is a valid handle returned by `CreateFileMappingW`.
        let view = unsafe { MapViewOfFile(mapping, FILE_MAP_ALL_ACCESS, 0, 0, FX_SHM_CAPACITY) };
        if view.Value.is_null() {
            // SAFETY: Close mapping handle on error.
            unsafe {
                let _ = CloseHandle(mapping);
            }
            return Err(std::io::Error::last_os_error());
        }

        // SAFETY: Creating/opening named auto-reset event for FX updates.
        let event = unsafe { CreateEventW(None, false, false, PCWSTR(evt_w.as_ptr())) }.map_err(
            |e| {
                // SAFETY: Clean up view and mapping on error.
                unsafe {
                    let _ = UnmapViewOfFile(view);
                    let _ = CloseHandle(mapping);
                }
                std::io::Error::other(format!("FX CreateEventW failed: {e}"))
            },
        )?;

        Ok(Self {
            mapping,
            view,
            event,
        })
    }

    fn publish(&self, snap: &crate::ipc_broker::ExplorerFxSnapshot) {
        // SAFETY: `view.Value` points to 64 writable bytes, 64KB-aligned; offset 8 is 8-byte aligned.
        let buf =
            unsafe { std::slice::from_raw_parts_mut(self.view.Value as *mut u8, FX_SHM_CAPACITY) };
        // SAFETY: Offset 8 inside 64KB-aligned mapping is 8-byte aligned for `AtomicU64`.
        let seq_atomic = unsafe { &*(buf.as_ptr().add(8) as *const AtomicU64) };
        let next_rev = (seq_atomic.load(Ordering::Acquire) / 2).saturating_add(1);
        let odd_seq = next_rev.saturating_mul(2).saturating_sub(1);
        let even_seq = next_rev.saturating_mul(2);

        seq_atomic.store(odd_seq, Ordering::Release);
        std::sync::atomic::fence(Ordering::SeqCst);

        buf[0..4].copy_from_slice(&FX_SHM_MAGIC.to_le_bytes());
        buf[4..8].copy_from_slice(&FX_SHM_VERSION.to_le_bytes());
        buf[16] = u8::from(snap.hide_focus_rect);
        buf[17] = u8::from(snap.zebra_stripes);
        buf[18] = snap.zebra_opacity;
        buf[19] = u8::from(snap.folder_sizes_in_system_column);
        buf[20] = u8::from(snap.mix_folders_when_sorting);
        buf[21] = u8::from(snap.skip_system_folders);
        buf[22] = u8::from(snap.skip_network_drives);
        buf[23..FX_SHM_CAPACITY].fill(0);

        std::sync::atomic::fence(Ordering::SeqCst);
        seq_atomic.store(even_seq, Ordering::Release);

        // SAFETY: `self.event` is a valid Win32 event handle.
        unsafe {
            let _ = SetEvent(self.event);
        }
    }
}

impl Drop for FxShmPublisher {
    fn drop(&mut self) {
        // SAFETY: `view`, `mapping`, and `event` are valid Win32 handles owned by `FxShmPublisher`.
        unsafe {
            let _ = UnmapViewOfFile(self.view);
            let _ = CloseHandle(self.mapping);
            let _ = CloseHandle(self.event);
        }
    }
}

static FX_PUBLISHERS: OnceLock<Mutex<HashMap<(String, String), FxShmPublisher>>> = OnceLock::new();

pub fn publish_fx_snapshot_on(
    shm_name: &str,
    event_name: &str,
    snap: &crate::ipc_broker::ExplorerFxSnapshot,
) -> std::io::Result<()> {
    let map = FX_PUBLISHERS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = map
        .lock()
        .map_err(|_| std::io::Error::other("fx publisher lock poisoned"))?;
    let key = (shm_name.to_string(), event_name.to_string());
    if !guard.contains_key(&key) {
        let publisher = FxShmPublisher::create_or_open(shm_name, event_name)?;
        guard.insert(key.clone(), publisher);
    }
    guard
        .get(&key)
        .expect("fx publisher inserted")
        .publish(snap);
    Ok(())
}

pub fn publish_fx_snapshot(snap: &crate::ipc_broker::ExplorerFxSnapshot) -> std::io::Result<()> {
    publish_fx_snapshot_on(FX_SHM_NAME, FX_EVENT_NAME, snap)
}

pub fn read_fx_snapshot_from(shm_name: &str) -> Option<crate::ipc_broker::ExplorerFxSnapshot> {
    let shm_w = to_wide_null(shm_name);
    // SAFETY: Opening existing named FX shared-memory section for read-only access.
    let mapping = unsafe { OpenFileMappingW(FILE_MAP_READ.0, false, PCWSTR(shm_w.as_ptr())) }.ok()?;
    // SAFETY: `mapping` is a valid read-only file mapping handle.
    let view = unsafe { MapViewOfFile(mapping, FILE_MAP_READ, 0, 0, FX_SHM_CAPACITY) };
    if view.Value.is_null() {
        // SAFETY: Closing valid `mapping` handle on error.
        unsafe {
            let _ = CloseHandle(mapping);
        }
        return None;
    }

    let mut result = None;
    // SAFETY: `view.Value` points to `FX_SHM_CAPACITY` readable bytes.
    let buf = unsafe { std::slice::from_raw_parts(view.Value as *const u8, FX_SHM_CAPACITY) };
    // SAFETY: Offset 8 inside 64KB-aligned mapping is 8-byte aligned for `AtomicU64`.
    let seq_atomic = unsafe { &*(buf.as_ptr().add(8) as *const AtomicU64) };

    for _ in 0..4 {
        let seq1 = seq_atomic.load(Ordering::Acquire);
        if seq1 == 0 || (seq1 & 1) != 0 {
            std::hint::spin_loop();
            continue;
        }
        let magic = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]);
        let version = u32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]);
        if magic != FX_SHM_MAGIC || version != FX_SHM_VERSION {
            break;
        }
        let snap = crate::ipc_broker::ExplorerFxSnapshot {
            hide_focus_rect: buf[16] != 0,
            zebra_stripes: buf[17] != 0,
            zebra_opacity: buf[18],
            folder_sizes_in_system_column: buf[19] != 0,
            mix_folders_when_sorting: buf[20] != 0,
            skip_system_folders: buf[21] != 0,
            skip_network_drives: buf[22] != 0,
        };
        std::sync::atomic::fence(Ordering::Acquire);
        let seq2 = seq_atomic.load(Ordering::Acquire);
        if seq1 == seq2 {
            result = Some(snap);
            break;
        }
    }

    // SAFETY: Unmapping and closing handles opened above.
    unsafe {
        let _ = UnmapViewOfFile(view);
        let _ = CloseHandle(mapping);
    }

    result
}

pub fn read_fx_snapshot() -> Option<crate::ipc_broker::ExplorerFxSnapshot> {
    read_fx_snapshot_from(FX_SHM_NAME)
}

pub fn wait_for_fx_update_on(event_name: &str, timeout_ms: u32) -> bool {
    let evt_w = to_wide_null(event_name);
    // SAFETY: Creating or opening the named auto-reset FX event so callers can block at 0% CPU even before tray starts.
    let Ok(event) = (unsafe { CreateEventW(None, false, false, PCWSTR(evt_w.as_ptr())) }) else {
        std::thread::sleep(std::time::Duration::from_millis(timeout_ms.min(250) as u64));
        return false;
    };
    // SAFETY: `event` is a valid Win32 event handle.
    let signaled = unsafe { WaitForSingleObject(event, timeout_ms) == WAIT_OBJECT_0 };
    // SAFETY: Closing locally opened handle.
    unsafe {
        let _ = CloseHandle(event);
    }
    signaled
}

pub fn wait_for_fx_update(timeout_ms: u32) -> bool {
    wait_for_fx_update_on(FX_EVENT_NAME, timeout_ms)
}

#[cfg(test)]
mod tests {
    use super::*;
    use explorer_glass_core::{ExplorerBackdropMode, NoisePattern};
    use tempfile::tempdir;

    #[test]
    fn test_glass_config_save_and_load_roundtrip() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("glass_config.json");

        let mut cfg = GlassConfig::default();
        cfg.mode = ExplorerBackdropMode::Glass;
        cfg.blur_radius = 42.0;
        cfg.noise_pattern = NoisePattern::RoughFrost;
        cfg.noise_intensity = 0.25;
        cfg.explorer_areas.nav_pane = false;

        save_glass_config_to(&path, &cfg).unwrap();
        let loaded = load_glass_config_from(&path);
        assert_eq!(loaded.mode, ExplorerBackdropMode::Glass);
        assert_eq!(loaded.blur_radius, 42.0);
        assert_eq!(loaded.noise_pattern, NoisePattern::RoughFrost);
        assert!(!loaded.explorer_areas.nav_pane);
    }

    #[test]
    fn test_glass_shm_publish_read_and_revision_increment() {
        let pid = std::process::id();
        let shm_name = format!("Local\\ExplorerGlassTestShm_{pid}");
        let evt_name = format!("Local\\ExplorerGlassTestEvt_{pid}");

        let mut p1 = GlassLivePayload::default();
        p1.config.mode = ExplorerBackdropMode::Glass;
        p1.config.blur_radius = 24.0;
        p1.capability = DwmBackendCapability::Win10SharedVisual {
            update_flags: 1,
            use_unit_scale: true,
        };

        let rev1 = publish_glass_state_on(&shm_name, &evt_name, &p1).unwrap();
        assert_eq!(rev1, 1);

        let snap1 = read_glass_shm_snapshot_from(&shm_name).unwrap();
        assert_eq!(snap1.revision, 1);
        assert_eq!(snap1.payload.config.blur_radius, 24.0);
        assert_eq!(snap1.payload.config.mode, ExplorerBackdropMode::Glass);

        // Named event was signaled by publish
        assert!(wait_for_glass_update_on(&evt_name, 50));

        let mut p2 = snap1.payload.clone();
        p2.config.blur_radius = 36.0;
        p2.kill_switch = true;

        let rev2 = publish_glass_state_on(&shm_name, &evt_name, &p2).unwrap();
        assert_eq!(rev2, 2);

        let snap2 = read_glass_shm_snapshot_from(&shm_name).unwrap();
        assert_eq!(snap2.revision, 2);
        assert_eq!(snap2.payload.config.blur_radius, 36.0);
        assert!(snap2.payload.kill_switch);
    }

    #[test]
    fn test_preview_taskbar_state_serde_compatibility() {
        let legacy_json = r#"{"revision":5,"kill_switch":false,"diag_seq":0}"#;
        let decoded: GlassLivePayload = serde_json::from_str(legacy_json).expect("decode legacy");
        assert_eq!(decoded.preview_taskbar_state, None);

        let mut with_preview = GlassLivePayload::default();
        with_preview.preview_taskbar_state = Some(2);
        let serialized = serde_json::to_string(&with_preview).expect("encode preview");
        let roundtrip: GlassLivePayload =
            serde_json::from_str(&serialized).expect("decode preview");
        assert_eq!(roundtrip.preview_taskbar_state, Some(2));
    }

    #[test]
    fn test_uwp_shared_config_layout_and_roundtrip() {
        assert_eq!(std::mem::size_of::<GlassUwpSurfaceReport>(), 48);
        assert_eq!(std::mem::size_of::<GlassUwpSharedConfig>(), 256);
        assert_eq!(std::mem::offset_of!(GlassUwpSharedConfig, start_report), 64);
        assert_eq!(std::mem::offset_of!(GlassUwpSharedConfig, search_report), 112);
        assert_eq!(std::mem::offset_of!(GlassUwpSharedConfig, start_backdrop), 224);
        assert_eq!(std::mem::offset_of!(GlassUwpSharedConfig, search_backdrop), 232);
        let mut payload = GlassLivePayload::default();
        payload.config.mode = ExplorerBackdropMode::Glass;
        payload.config.blur_radius = 32.0;
        payload.config.shell_surfaces.start_menu = true;
        payload.config.shell_surfaces.search = false;
        let cfg = GlassUwpSharedConfig::from_payload(&payload, true, 4);
        let magic = cfg.magic;
        let ver = cfg.version;
        let seq = cfg.seq;
        let blur = cfg.blur_radius;
        assert_eq!(magic, GLASS_UWP_SHM_MAGIC);
        assert_eq!(ver, GLASS_UWP_SHM_VERSION);
        assert_eq!(seq, 4);
        assert_eq!(cfg.enabled_global, 1);
        assert_eq!(cfg.enabled_start, 1);
        assert_eq!(cfg.enabled_search, 0);
        assert_eq!(blur, 32.0);
    }

    #[test]
    fn test_uwp_shm_clip_handshake_layout_preserves_v2_abi() {
        assert_eq!(std::mem::size_of::<GlassUwpSurfaceReport>(), 48);
        assert_eq!(std::mem::size_of::<GlassUwpSharedConfig>(), 256);
        assert_eq!(std::mem::offset_of!(GlassUwpSurfaceReport, clip_flags), 40);
        assert_eq!(
            std::mem::offset_of!(GlassUwpSurfaceReport, clipped_radius_tenths),
            44
        );
        assert_eq!(std::mem::offset_of!(GlassUwpSharedConfig, diag_enabled), 56);
        assert_eq!(std::mem::offset_of!(GlassUwpSharedConfig, start_backdrop), 224);
        assert_eq!(std::mem::offset_of!(GlassUwpSharedConfig, search_backdrop), 232);
        assert_eq!(GLASS_UWP_CLIP_APPLIED, 1);
        assert_eq!(GLASS_UWP_CLIP_FAILED, 2);

        let mut payload = GlassLivePayload::default();
        assert_eq!(GlassUwpSharedConfig::from_payload(&payload, true, 2).diag_enabled, 0);
        payload.diag_seq = 7;
        assert_eq!(GlassUwpSharedConfig::from_payload(&payload, true, 4).diag_enabled, 1);
    }

    #[test]
    fn test_fx_shm_publish_read_and_event_wakeup() {
        let pid = std::process::id();
        let shm_name = format!("Local\\ExplorerTagsFxTestShm_{pid}");
        let evt_name = format!("Local\\ExplorerTagsFxTestEvt_{pid}");

        let snap = crate::ipc_broker::ExplorerFxSnapshot {
            hide_focus_rect: true,
            zebra_stripes: true,
            zebra_opacity: 22,
            folder_sizes_in_system_column: false,
            mix_folders_when_sorting: true,
            skip_system_folders: false,
            skip_network_drives: false,
        };
        publish_fx_snapshot_on(&shm_name, &evt_name, &snap).expect("publish fx snapshot");
        let loaded = read_fx_snapshot_from(&shm_name).expect("read fx snapshot");
        assert_eq!(loaded, snap);
        assert!(wait_for_fx_update_on(&evt_name, 500));
        assert_eq!(FX_SHM_NAME, "Local\\ExplorerTagsFxShmV1");
        assert_eq!(FX_EVENT_NAME, "Local\\ExplorerTagsFxChanged");
    }
}
