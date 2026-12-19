use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use windows::core::{w, PCSTR};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};
use windows::Win32::System::Registry::{
    RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_LOCAL_MACHINE, KEY_READ,
};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct OsBuildInfo {
    pub major: u32,
    pub minor: u32,
    pub build: u32,
    pub ubr: u32,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum OsClass {
    Win10Supported,
    Win11,
    Unsupported,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct DwmApiFingerprint {
    pub file_size: u64,
    pub pe_timestamp: u32,
}

#[repr(C)]
#[allow(non_snake_case)]
struct RtlOsVersionInfoW {
    dwOSVersionInfoSize: u32,
    dwMajorVersion: u32,
    dwMinorVersion: u32,
    dwBuildNumber: u32,
    dwPlatformId: u32,
    szCSDVersion: [u16; 128],
}

type RtlGetVersionFn = unsafe extern "system" fn(*mut RtlOsVersionInfoW) -> i32;

/// Queries the true Windows version via `ntdll!RtlGetVersion` (ignores compatibility manifest shims).
pub fn detect_os_build() -> OsBuildInfo {
    let mut info = RtlOsVersionInfoW {
        dwOSVersionInfoSize: std::mem::size_of::<RtlOsVersionInfoW>() as u32,
        dwMajorVersion: 0,
        dwMinorVersion: 0,
        dwBuildNumber: 0,
        dwPlatformId: 0,
        szCSDVersion: [0u16; 128],
    };

    // SAFETY: `ntdll.dll` is loaded in every Win32 process; `info` is stack-allocated with exact `dwOSVersionInfoSize`.
    let ok = unsafe {
        let h_nt = GetModuleHandleW(w!("ntdll.dll"))
            .or_else(|_| LoadLibraryExW(w!("ntdll.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32));
        if let Ok(h) = h_nt {
            if let Some(proc) = GetModuleHandleW(w!("ntdll.dll"))
                .ok()
                .and(windows::Win32::System::LibraryLoader::GetProcAddress(
                    h,
                    PCSTR(c"RtlGetVersion".as_ptr() as _),
                ))
            {
                let rtl_get_version: RtlGetVersionFn = std::mem::transmute(proc);
                rtl_get_version(&mut info) == 0
            } else {
                false
            }
        } else {
            false
        }
    };

    let ubr = read_registry_ubr().unwrap_or(0);
    if ok {
        OsBuildInfo {
            major: info.dwMajorVersion,
            minor: info.dwMinorVersion,
            build: info.dwBuildNumber,
            ubr,
        }
    } else {
        OsBuildInfo {
            major: 0,
            minor: 0,
            build: 0,
            ubr,
        }
    }
}

fn read_registry_ubr() -> Option<u32> {
    let mut hkey = HKEY::default();
    let subkey = w!("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion");
    // SAFETY: Reading a standard read-only HKLM DWORD key into a stack `u32` buffer.
    unsafe {
        if RegOpenKeyExW(HKEY_LOCAL_MACHINE, subkey, 0, KEY_READ, &mut hkey).is_err() {
            return None;
        }
        let mut val = 0u32;
        let mut size = std::mem::size_of::<u32>() as u32;
        let res = RegQueryValueExW(
            hkey,
            w!("UBR"),
            None,
            None,
            Some(&mut val as *mut u32 as *mut u8),
            Some(&mut size),
        );
        let _ = RegCloseKey(hkey);
        res.ok().is_ok().then_some(val)
    }
}

pub fn classify_os(info: OsBuildInfo) -> OsClass {
    if info.major >= 10 && info.build >= 22000 {
        OsClass::Win11
    } else if info.major == 10 && info.build >= 18362 {
        OsClass::Win10Supported
    } else {
        OsClass::Unsupported
    }
}

pub fn system_dwmapi_path() -> PathBuf {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string());
    PathBuf::from(root).join("System32").join("dwmapi.dll")
}

/// Reads file size and PE COFF `TimeDateStamp` of `System32\dwmapi.dll` for cache invalidation.
pub fn read_dwmapi_fingerprint() -> Result<DwmApiFingerprint, String> {
    let path = system_dwmapi_path();
    let mut file = File::open(&path).map_err(|e| format!("open {}: {e}", path.display()))?;
    let file_size = file
        .metadata()
        .map_err(|e| format!("metadata {}: {e}", path.display()))?
        .len();

    let mut dos = [0u8; 0x40];
    file.read_exact(&mut dos)
        .map_err(|e| format!("read DOS header: {e}"))?;
    if &dos[0..2] != b"MZ" {
        return Err("dwmapi.dll missing MZ header".to_string());
    }
    let e_lfanew = u32::from_le_bytes([dos[0x3C], dos[0x3D], dos[0x3E], dos[0x3F]]) as u64;

    file.seek(SeekFrom::Start(e_lfanew))
        .map_err(|e| format!("seek PE header: {e}"))?;
    let mut pe_hdr = [0u8; 12];
    file.read_exact(&mut pe_hdr)
        .map_err(|e| format!("read PE header: {e}"))?;
    if &pe_hdr[0..4] != b"PE\0\0" {
        return Err("dwmapi.dll missing PE signature".to_string());
    }
    let pe_timestamp = u32::from_le_bytes([pe_hdr[8], pe_hdr[9], pe_hdr[10], pe_hdr[11]]);

    Ok(DwmApiFingerprint {
        file_size,
        pe_timestamp,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_rtl_get_version_non_zero() {
        let info = detect_os_build();
        assert!(info.major >= 10, "expected major >= 10, got {:?}", info);
        assert!(info.build >= 18362, "expected build >= 18362, got {:?}", info);
    }

    #[test]
    fn test_dwmapi_fingerprint_reads_system32() {
        let fp = read_dwmapi_fingerprint().expect("dwmapi.dll fingerprint should succeed");
        assert!(fp.file_size > 16_384);
        assert!(fp.pe_timestamp != 0);
    }
}
