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
use windows::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0};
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
}
