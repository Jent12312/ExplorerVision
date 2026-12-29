use std::collections::HashSet;
use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex, Once, OnceLock};
use std::time::Duration;

use explorer_tags_core::{
    ensure_storage_symbols_resolved, extract_pe_rsds, get_uwp_shm_handles,
    load_cached_storage_offsets, load_glass_config, system_windows_storage_path, GlassUwpInitParams,
    GLASS_UWP_TARGET_SEARCH, GLASS_UWP_TARGET_START,
};
use windows::core::{w, PCSTR, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    CloseHandle, DuplicateHandle, FreeLibrary, LocalFree, DUPLICATE_SAME_ACCESS, HANDLE, HLOCAL,
    HMODULE,
};
use windows::Win32::Security::Authorization::{
    ConvertStringSidToSidW, GetNamedSecurityInfoW, SetEntriesInAclW, SetNamedSecurityInfoW,
    EXPLICIT_ACCESS_W, GRANT_ACCESS, SE_FILE_OBJECT, TRUSTEE_IS_SID, TRUSTEE_IS_WELL_KNOWN_GROUP,
    TRUSTEE_W,
};
use windows::Win32::Security::{
    ACL, DACL_SECURITY_INFORMATION, NO_INHERITANCE, PSECURITY_DESCRIPTOR, PSID,
};
use windows::Win32::System::Diagnostics::Debug::WriteProcessMemory;
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Module32FirstW, Module32NextW, Process32FirstW, Process32NextW,
    MODULEENTRY32W, PROCESSENTRY32W, TH32CS_SNAPMODULE, TH32CS_SNAPMODULE32, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::LibraryLoader::{
    GetModuleHandleW, GetProcAddress, LoadLibraryExW, DONT_RESOLVE_DLL_REFERENCES,
};
use windows::Win32::System::Memory::{
    VirtualAllocEx, VirtualFreeEx, MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE,
};
use windows::Win32::System::Threading::{
    CreateRemoteThread, GetCurrentProcess, GetExitCodeProcess, OpenProcess, WaitForSingleObject,
    LPTHREAD_START_ROUTINE, PROCESS_CREATE_THREAD, PROCESS_DUP_HANDLE, PROCESS_QUERY_INFORMATION,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_VM_OPERATION, PROCESS_VM_READ, PROCESS_VM_WRITE,
};

struct OwnedHandle(HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0 .0.is_null() && !self.0.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct NativeHooksStatus {
    pub symbols_ready: bool,
    pub attached_pids: Vec<u32>,
    pub status_text: String,
}

static LAST_STATUS: OnceLock<Mutex<NativeHooksStatus>> = OnceLock::new();
static WATCHER_ONCE: Once = Once::new();
static UWP_ATTACHED_PIDS: OnceLock<Mutex<HashSet<u32>>> = OnceLock::new();
static WATCHER_WAKE: OnceLock<(Mutex<bool>, Condvar)> = OnceLock::new();
static GLASS_TARGET_ACTIVE: AtomicBool = AtomicBool::new(false);
static GLASS_TARGET_START: AtomicBool = AtomicBool::new(false);
static GLASS_TARGET_SEARCH: AtomicBool = AtomicBool::new(false);

fn watcher_wake() -> &'static (Mutex<bool>, Condvar) {
    WATCHER_WAKE.get_or_init(|| (Mutex::new(false), Condvar::new()))
}

pub fn trigger_immediate_reattach() {
    let (lock, cvar) = watcher_wake();
    if let Ok(mut pending) = lock.lock() {
        *pending = true;
        cvar.notify_all();
    }
}

pub fn notify_glass_targets_changed(glass_active: bool, start_enabled: bool, search_enabled: bool) {
    GLASS_TARGET_ACTIVE.store(glass_active, Ordering::Release);
    GLASS_TARGET_START.store(start_enabled, Ordering::Release);
    GLASS_TARGET_SEARCH.store(search_enabled, Ordering::Release);
    trigger_immediate_reattach();
}

fn wait_for_watcher_wakeup(timeout: Duration) -> bool {
    let (lock, cvar) = watcher_wake();
    let Ok(mut pending) = lock.lock() else {
        std::thread::sleep(timeout);
        return false;
    };
    if *pending {
        *pending = false;
        return true;
    }
    let Ok((mut guard, _)) = cvar.wait_timeout_while(pending, timeout, |p| !*p) else {
        return false;
    };
    if *guard {
        *guard = false;
        true
    } else {
        false
    }
}

fn uwp_attached_pids() -> &'static Mutex<HashSet<u32>> {
    UWP_ATTACHED_PIDS.get_or_init(|| Mutex::new(HashSet::new()))
}

fn find_uwp_glass_dll_path() -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            candidates.push(parent.join("ExplorerGlassUwp.dll"));
        }
    }
    candidates.push(explorer_tags_core::TagsStore::app_data_dir().join("ExplorerGlassUwp.dll"));
    candidates.push(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("target")
            .join("release")
            .join("ExplorerGlassUwp.dll"),
    );
    candidates.push(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("target")
            .join("debug")
            .join("ExplorerGlassUwp.dll"),
    );
    candidates.into_iter().find(|p| p.is_file())
}

fn list_uwp_target_pids(start_enabled: bool, search_enabled: bool) -> Vec<(u32, u32)> {
    let mut out = Vec::new();
    if !start_enabled && !search_enabled {
        return out;
    }
    // SAFETY: Enumerating running processes via ToolHelp32 snapshot.
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return out;
        };
        let _guard = OwnedHandle(snap);
        let mut pe = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        if Process32FirstW(snap, &mut pe).is_ok() {
            loop {
                let nul = pe
                    .szExeFile
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(pe.szExeFile.len());
                let exe = String::from_utf16_lossy(&pe.szExeFile[..nul]);
                if pe.th32ProcessID != 0 {
                    if start_enabled && exe.eq_ignore_ascii_case("StartMenuExperienceHost.exe") {
                        out.push((pe.th32ProcessID, GLASS_UWP_TARGET_START));
                    } else if search_enabled
                        && (exe.eq_ignore_ascii_case("SearchApp.exe")
                            || exe.eq_ignore_ascii_case("SearchUI.exe"))
                    {
                        out.push((pe.th32ProcessID, GLASS_UWP_TARGET_SEARCH));
                    }
                }
                if Process32NextW(snap, &mut pe).is_err() {
                    break;
                }
            }
        }
    }
    out
}

/// Grants `ALL APPLICATION PACKAGES` (`S-1-15-2-1`) and `ALL RESTRICTED APPLICATION PACKAGES`
/// (`S-1-15-2-2`) Read & Execute rights by merging ACEs into the existing file DACL so owner,
/// Administrators, and SYSTEM permissions are preserved.
pub fn ensure_appcontainer_read_execute_acl(path: &Path) {
    let clean = path.to_string_lossy();
    let clean = clean.strip_prefix(r"\\?\").unwrap_or(&clean);
    let mut path_w: Vec<u16> = clean.encode_utf16().chain(std::iter::once(0)).collect();

    // FILE_GENERIC_READ | FILE_GENERIC_EXECUTE = 0x0012_00A9
    const RX_ACCESS: u32 = 0x0012_00A9;

    // SAFETY: Reading the existing file DACL, merging well-known AppContainer SID ACEs, writing back,
    // and freeing all Win32 security allocations.
    unsafe {
        let mut old_dacl: *mut ACL = std::ptr::null_mut();
        let mut sd = PSECURITY_DESCRIPTOR::default();
        if GetNamedSecurityInfoW(
            PCWSTR(path_w.as_ptr()),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            None,
            None,
            Some(&mut old_dacl),
            None,
            &mut sd,
        )
        .0 != 0
        {
            return;
        }

        let mut sids: Vec<PSID> = Vec::new();
        for sid_str in [w!("S-1-15-2-1"), w!("S-1-15-2-2")] {
            let mut psid = PSID::default();
            if ConvertStringSidToSidW(sid_str, &mut psid).is_ok() && !psid.is_invalid() {
                sids.push(psid);
            }
        }
        if !sids.is_empty() {
            let eas: Vec<EXPLICIT_ACCESS_W> = sids
                .iter()
                .map(|&psid| EXPLICIT_ACCESS_W {
                    grfAccessPermissions: RX_ACCESS,
                    grfAccessMode: GRANT_ACCESS,
                    grfInheritance: NO_INHERITANCE,
                    Trustee: TRUSTEE_W {
                        TrusteeForm: TRUSTEE_IS_SID,
                        TrusteeType: TRUSTEE_IS_WELL_KNOWN_GROUP,
                        ptstrName: PWSTR(psid.0 as *mut u16),
                        ..Default::default()
                    },
                })
                .collect();

            let mut new_acl: *mut ACL = std::ptr::null_mut();
            let existing = if old_dacl.is_null() {
                None
            } else {
                Some(old_dacl as *const ACL)
            };
            if SetEntriesInAclW(Some(&eas), existing, &mut new_acl).0 == 0 && !new_acl.is_null() {
                let _ = SetNamedSecurityInfoW(
                    PCWSTR(path_w.as_mut_ptr()),
                    SE_FILE_OBJECT,
                    DACL_SECURITY_INFORMATION,
                    PSID::default(),
                    PSID::default(),
                    Some(new_acl),
                    None,
                );
                let _ = LocalFree(HLOCAL(new_acl as *mut c_void));
            }
            for psid in sids {
                let _ = LocalFree(HLOCAL(psid.0));
            }
        }
        if !sd.0.is_null() {
            let _ = LocalFree(HLOCAL(sd.0));
        }
    }
}

fn inject_uwp_glass_into_pid(
    pid: u32,
    target_kind: u32,
    dll_path: &Path,
    init_rva: usize,
    shm_src: HANDLE,
    evt_src: HANDLE,
) -> Result<(), String> {
    let clean_str = dll_path.to_string_lossy();
    let clean_str = clean_str.strip_prefix(r"\\?\").unwrap_or(&clean_str);
    let path_wide: Vec<u16> = Path::new(clean_str)
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    // SAFETY: Standard Win32 cross-process DLL load + DuplicateHandle IPC init for UWP shell hosts.
    unsafe {
        let access = PROCESS_CREATE_THREAD
            | PROCESS_QUERY_INFORMATION
            | PROCESS_VM_OPERATION
            | PROCESS_VM_WRITE
            | PROCESS_VM_READ
            | PROCESS_DUP_HANDLE;
        let h_proc = OpenProcess(access, false, pid)
            .map_err(|e| format!("OpenProcess(UWP {pid}): {e}"))?;
        let _proc_guard = OwnedHandle(h_proc);

        let mut remote_base = find_remote_module_base(pid, "ExplorerGlassUwp.dll");
        if remote_base.is_none() {
            let byte_len = path_wide.len() * std::mem::size_of::<u16>();
            let remote_mem =
                VirtualAllocEx(h_proc, None, byte_len, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE);
            if remote_mem.is_null() {
                return Err(format!("VirtualAllocEx failed for UWP pid {pid}"));
            }
            if WriteProcessMemory(
                h_proc,
                remote_mem,
                path_wide.as_ptr() as *const c_void,
                byte_len,
                None,
            )
            .is_err()
            {
                let _ = VirtualFreeEx(h_proc, remote_mem, 0, MEM_RELEASE);
                return Err(format!("WriteProcessMemory failed for UWP pid {pid}"));
            }
            let k32 = GetModuleHandleW(w!("kernel32.dll"))
                .map_err(|e| format!("GetModuleHandleW(kernel32): {e}"))?;
            let load_lib = GetProcAddress(k32, PCSTR(b"LoadLibraryW\0".as_ptr()))
                .ok_or_else(|| "LoadLibraryW missing".to_string())?;
            let load_routine: LPTHREAD_START_ROUTINE = Some(std::mem::transmute(load_lib));
            let h_thread =
                CreateRemoteThread(h_proc, None, 0, load_routine, Some(remote_mem), 0, None)
                    .map_err(|e| format!("CreateRemoteThread(LoadLibraryW UWP {pid}): {e}"))?;
            let _ = WaitForSingleObject(h_thread, 8000);
            let _ = CloseHandle(h_thread);
            let _ = VirtualFreeEx(h_proc, remote_mem, 0, MEM_RELEASE);
            remote_base = find_remote_module_base(pid, "ExplorerGlassUwp.dll");
        }

        let Some(base) = remote_base else {
            return Err(format!("ExplorerGlassUwp.dll failed to map into pid {pid}"));
        };

        let cur_proc = GetCurrentProcess();
        let mut remote_shm = HANDLE::default();
        let mut remote_evt = HANDLE::default();
        DuplicateHandle(
            cur_proc,
            shm_src,
            h_proc,
            &mut remote_shm,
            0x0006, // FILE_MAP_READ | FILE_MAP_WRITE
            false,
            windows::Win32::Foundation::DUPLICATE_HANDLE_OPTIONS(0),
        )
        .map_err(|e| format!("DuplicateHandle(shm -> UWP {pid}): {e}"))?;
        DuplicateHandle(
            cur_proc,
            evt_src,
            h_proc,
            &mut remote_evt,
            0,
            false,
            DUPLICATE_SAME_ACCESS,
        )
        .map_err(|e| format!("DuplicateHandle(evt -> UWP {pid}): {e}"))?;

        let params = GlassUwpInitParams {
            shm_handle: remote_shm.0 as usize as u64,
            event_handle: remote_evt.0 as usize as u64,
            target_kind,
            _pad: 0,
        };
        let params_len = std::mem::size_of::<GlassUwpInitParams>();
        let remote_params =
            VirtualAllocEx(h_proc, None, params_len, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE);
        if remote_params.is_null() {
            return Err(format!("VirtualAllocEx(params) failed for UWP pid {pid}"));
        }
        if WriteProcessMemory(
            h_proc,
            remote_params,
            &params as *const GlassUwpInitParams as *const c_void,
            params_len,
            None,
        )
        .is_err()
        {
            let _ = VirtualFreeEx(h_proc, remote_params, 0, MEM_RELEASE);
            return Err(format!("WriteProcessMemory(params) failed for UWP pid {pid}"));
        }

        let init_fn: LPTHREAD_START_ROUTINE = Some(std::mem::transmute(base + init_rva));
        let h_init = CreateRemoteThread(h_proc, None, 0, init_fn, Some(remote_params), 0, None)
            .map_err(|e| format!("CreateRemoteThread(ExplorerGlassUwpInit {pid}): {e}"))?;
        let _ = WaitForSingleObject(h_init, 3000);
        let _ = CloseHandle(h_init);
        let _ = VirtualFreeEx(h_proc, remote_params, 0, MEM_RELEASE);
    }

    Ok(())
}

pub fn attach_to_uwp_shell_hosts(start_enabled: bool, search_enabled: bool) {
    if !start_enabled && !search_enabled {
        return;
    }
    let Some(dll_path) = find_uwp_glass_dll_path() else {
        return;
    };
    ensure_appcontainer_read_execute_acl(&dll_path);
    let Ok(init_rva) = get_local_export_rva(&dll_path, b"ExplorerGlassUwpInit\0") else {
        return;
    };
    let Some((shm_src, evt_src)) = get_uwp_shm_handles() else {
        return;
    };

    let targets = list_uwp_target_pids(start_enabled, search_enabled);
    if let Ok(mut seen) = uwp_attached_pids().lock() {
        seen.retain(|&pid| is_pid_alive(pid));
    }
    for (pid, target_kind) in targets {
        let already = uwp_attached_pids()
            .lock()
            .map(|s| s.contains(&pid))
            .unwrap_or(false);
        if already {
            continue;
        }
        if inject_uwp_glass_into_pid(pid, target_kind, &dll_path, init_rva, shm_src, evt_src).is_ok()
        {
            if let Ok(mut seen) = uwp_attached_pids().lock() {
                seen.insert(pid);
            }
        }
    }
}

fn status_lock() -> &'static Mutex<NativeHooksStatus> {
    LAST_STATUS.get_or_init(|| {
        Mutex::new(NativeHooksStatus {
            symbols_ready: false,
            attached_pids: Vec::new(),
            status_text: "Подготовка встроенных перехватов Проводника...".to_string(),
        })
    })
}

pub fn get_native_hooks_status() -> NativeHooksStatus {
    status_lock()
        .lock()
        .map(|s| s.clone())
        .unwrap_or(NativeHooksStatus {
            symbols_ready: false,
            attached_pids: Vec::new(),
            status_text: "Неизвестное состояние".to_string(),
        })
}

fn find_shell_dll_path() -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            candidates.push(parent.join("ExplorerTags.dll"));
        }
    }
    candidates.push(explorer_tags_core::TagsStore::app_data_dir().join("ExplorerTags.dll"));
    candidates.push(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("target")
            .join("release")
            .join("ExplorerTags.dll"),
    );
    candidates.push(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("target")
            .join("debug")
            .join("ExplorerTags.dll"),
    );

    candidates.into_iter().find(|p| p.is_file())
}

fn list_explorer_pids() -> Vec<u32> {
    let mut pids = Vec::new();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return pids;
        };
        let _guard = OwnedHandle(snap);

        let mut pe = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        if Process32FirstW(snap, &mut pe).is_ok() {
            loop {
                let nul = pe.szExeFile.iter().position(|&c| c == 0).unwrap_or(pe.szExeFile.len());
                let exe = String::from_utf16_lossy(&pe.szExeFile[..nul]);
                if exe.eq_ignore_ascii_case("explorer.exe") && pe.th32ProcessID != 0 {
                    pids.push(pe.th32ProcessID);
                }
                if Process32NextW(snap, &mut pe).is_err() {
                    break;
                }
            }
        }
    }
    pids
}

fn find_remote_module_base(pid: u32, module_name: &str) -> Option<usize> {
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPMODULE | TH32CS_SNAPMODULE32, pid).ok()?;
        let _guard = OwnedHandle(snap);

        let mut me = MODULEENTRY32W {
            dwSize: std::mem::size_of::<MODULEENTRY32W>() as u32,
            ..Default::default()
        };
        if Module32FirstW(snap, &mut me).is_ok() {
            loop {
                let nul = me.szModule.iter().position(|&c| c == 0).unwrap_or(me.szModule.len());
                let name = String::from_utf16_lossy(&me.szModule[..nul]);
                if name.eq_ignore_ascii_case(module_name) {
                    return Some(me.modBaseAddr as usize);
                }
                if Module32NextW(snap, &mut me).is_err() {
                    break;
                }
            }
        }
    }
    None
}

fn get_local_export_rva(dll_path: &Path, proc_name: &[u8]) -> Result<usize, String> {
    let clean = dll_path.to_string_lossy();
    let clean = clean.strip_prefix(r"\\?\").unwrap_or(&clean);
    let wide: Vec<u16> = clean.encode_utf16().chain(std::iter::once(0)).collect();

    unsafe {
        let hmod: HMODULE = LoadLibraryExW(PCWSTR(wide.as_ptr()), None, DONT_RESOLVE_DLL_REFERENCES)
            .map_err(|e| format!("LoadLibraryExW({clean}): {e}"))?;
        let proc = GetProcAddress(hmod, PCSTR(proc_name.as_ptr()));
        let base = hmod.0 as usize;
        let res = match proc {
            Some(p) => Ok((p as usize) - base),
            None => Err("Export ExplorerTagsStartHooks not found in ExplorerTags.dll".to_string()),
        };
        let _ = FreeLibrary(hmod);
        res
    }
}

fn inject_and_start_in_pid(pid: u32, dll_path: &Path, start_rva: usize) -> Result<(), String> {
    let clean_str = dll_path.to_string_lossy();
    let clean_str = clean_str.strip_prefix(r"\\?\").unwrap_or(&clean_str);
    let path_wide: Vec<u16> = Path::new(clean_str)
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    unsafe {
        let access = PROCESS_CREATE_THREAD
            | PROCESS_QUERY_INFORMATION
            | PROCESS_VM_OPERATION
            | PROCESS_VM_WRITE
            | PROCESS_VM_READ;
        let h_proc = OpenProcess(access, false, pid)
            .map_err(|e| format!("OpenProcess({pid}): {e}"))?;
        let _proc_guard = OwnedHandle(h_proc);

        let mut remote_base = find_remote_module_base(pid, "ExplorerTags.dll");
        if remote_base.is_none() {
            let byte_len = path_wide.len() * std::mem::size_of::<u16>();
            let remote_mem = VirtualAllocEx(h_proc, None, byte_len, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE);
            if remote_mem.is_null() {
                return Err(format!("VirtualAllocEx failed for pid {pid}"));
            }

            let write_res = WriteProcessMemory(
                h_proc,
                remote_mem,
                path_wide.as_ptr() as *const c_void,
                byte_len,
                None,
            );
            if write_res.is_err() {
                let _ = VirtualFreeEx(h_proc, remote_mem, 0, MEM_RELEASE);
                return Err(format!("WriteProcessMemory failed for pid {pid}"));
            }

            let k32 = GetModuleHandleW(w!("kernel32.dll"))
                .map_err(|e| format!("GetModuleHandleW(kernel32): {e}"))?;
            let load_lib = GetProcAddress(k32, PCSTR(b"LoadLibraryW\0".as_ptr()))
                .ok_or_else(|| "LoadLibraryW missing".to_string())?;
            let load_routine: LPTHREAD_START_ROUTINE = Some(std::mem::transmute(load_lib));

            let h_thread = CreateRemoteThread(h_proc, None, 0, load_routine, Some(remote_mem), 0, None)
                .map_err(|e| format!("CreateRemoteThread(LoadLibraryW): {e}"))?;
            let _ = WaitForSingleObject(h_thread, 8000);
            let _ = CloseHandle(h_thread);
            let _ = VirtualFreeEx(h_proc, remote_mem, 0, MEM_RELEASE);

            remote_base = find_remote_module_base(pid, "ExplorerTags.dll");
        }

        let Some(base) = remote_base else {
            return Err(format!("ExplorerTags.dll failed to map into explorer.exe ({pid})"));
        };

        let start_fn: LPTHREAD_START_ROUTINE = Some(std::mem::transmute(base + start_rva));
        let h_start = CreateRemoteThread(h_proc, None, 0, start_fn, None, 0, None)
            .map_err(|e| format!("CreateRemoteThread(ExplorerTagsStartHooks): {e}"))?;
        let _ = WaitForSingleObject(h_start, 2500);
        let _ = CloseHandle(h_start);
    }

    Ok(())
}

pub fn attach_to_all_explorers(resolve_symbols_if_needed: bool) -> NativeHooksStatus {
    let info_res = extract_pe_rsds(&system_windows_storage_path());
    let mut symbols_ready = info_res
        .as_ref()
        .ok()
        .and_then(|info| load_cached_storage_offsets(Some(&info.pdb_id)))
        .is_some();

    let mut symbol_err: Option<String> = None;
    if !symbols_ready && resolve_symbols_if_needed {
        match ensure_storage_symbols_resolved() {
            Ok(_) => symbols_ready = true,
            Err(e) => symbol_err = Some(e),
        }
    }

    let Some(dll_path) = find_shell_dll_path() else {
        let st = NativeHooksStatus {
            symbols_ready,
            attached_pids: Vec::new(),
            status_text: "ExplorerTags.dll не найден рядом с приложением".to_string(),
        };
        *status_lock().lock().unwrap() = st.clone();
        return st;
    };

    let start_rva = match get_local_export_rva(&dll_path, b"ExplorerTagsStartHooks\0") {
        Ok(rva) => rva,
        Err(e) => {
            let st = NativeHooksStatus {
                symbols_ready,
                attached_pids: Vec::new(),
                status_text: format!("Ошибка экспорта DLL: {e}"),
            };
            *status_lock().lock().unwrap() = st.clone();
            return st;
        }
    };

    let pids = list_explorer_pids();
    let mut attached = Vec::new();
    let mut last_err = None;

    for pid in pids {
        match inject_and_start_in_pid(pid, &dll_path, start_rva) {
            Ok(()) => attached.push(pid),
            Err(e) => last_err = Some(e),
        }
    }

    let status_text = if attached.is_empty() {
        last_err.unwrap_or_else(|| "Процесс explorer.exe не найден".to_string())
    } else if symbols_ready {
        format!(
            "Активно в explorer.exe (PID: {}) / PDB-символы Windows готовы",
            attached
                .iter()
                .map(|p| p.to_string())
                .collect::<Vec<_>>()
                .join(", ")
        )
    } else {
        format!(
            "Подключено к explorer.exe (PID: {}), но PDB-символы не получены: {}",
            attached
                .iter()
                .map(|p| p.to_string())
                .collect::<Vec<_>>()
                .join(", "),
            symbol_err.unwrap_or_else(|| "нет сети или кэша".to_string())
        )
    };

    let st = NativeHooksStatus {
        symbols_ready,
        attached_pids: attached,
        status_text,
    };
    *status_lock().lock().unwrap() = st.clone();
    st
}

fn is_pid_alive(pid: u32) -> bool {
    // SAFETY: Запрос кода завершения процесса с минимальными правами PROCESS_QUERY_LIMITED_INFORMATION.
    unsafe {
        let Ok(h_proc) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return false;
        };
        let _guard = OwnedHandle(h_proc);
        let mut code = 0u32;
        GetExitCodeProcess(h_proc, &mut code).is_ok() && code == 259
    }
}

pub fn start_native_hooks_watcher<F>(on_status_updated: F)
where
    F: Fn() + Send + Sync + 'static,
{
    WATCHER_ONCE.call_once(|| {
        let initial_cfg = load_glass_config();
        let initial_active =
            initial_cfg.mode == explorer_glass_core::ExplorerBackdropMode::Glass;
        GLASS_TARGET_ACTIVE.store(initial_active, Ordering::Release);
        GLASS_TARGET_START.store(initial_cfg.shell_surfaces.start_menu, Ordering::Release);
        GLASS_TARGET_SEARCH.store(initial_cfg.shell_surfaces.search, Ordering::Release);

        let _ = std::thread::Builder::new()
            .name("ExplorerTags-HookWatcher".to_string())
            .spawn(move || {
                let mut st = attach_to_all_explorers(true);
                if GLASS_TARGET_ACTIVE.load(Ordering::Acquire) {
                    attach_to_uwp_shell_hosts(
                        GLASS_TARGET_START.load(Ordering::Acquire),
                        GLASS_TARGET_SEARCH.load(Ordering::Acquire),
                    );
                }
                on_status_updated();
                let mut last_full_scan = std::time::Instant::now();
                let mut last_uwp_scan = std::time::Instant::now();

                loop {
                    let woken = wait_for_watcher_wakeup(Duration::from_secs(8));

                    let glass_active = GLASS_TARGET_ACTIVE.load(Ordering::Acquire);
                    let start_en = GLASS_TARGET_START.load(Ordering::Acquire);
                    let search_en = GLASS_TARGET_SEARCH.load(Ordering::Acquire);
                    let periodic_due = last_full_scan.elapsed() >= Duration::from_secs(60);

                    if glass_active && (start_en || search_en) {
                        let live_uwp_count = if let Ok(mut seen) = uwp_attached_pids().lock() {
                            seen.retain(|&pid| is_pid_alive(pid));
                            seen.len()
                        } else {
                            0
                        };
                        let expected_uwp = usize::from(start_en) + usize::from(search_en);
                        let uwp_retry_due =
                            live_uwp_count < expected_uwp && last_uwp_scan.elapsed() >= Duration::from_secs(60);
                        if woken || uwp_retry_due {
                            last_uwp_scan = std::time::Instant::now();
                            attach_to_uwp_shell_hosts(start_en, search_en);
                        }
                    }

                    let all_alive = !st.attached_pids.is_empty()
                        && st.attached_pids.iter().all(|&pid| is_pid_alive(pid));

                    if woken || !all_alive || periodic_due {
                        last_full_scan = std::time::Instant::now();
                        let pids = list_explorer_pids();
                        let has_new_pid = pids.iter().any(|pid| !st.attached_pids.contains(pid));
                        let need_attach = has_new_pid
                            || !all_alive
                            || pids.iter().any(|&pid| {
                                !st.attached_pids.contains(&pid)
                                    || find_remote_module_base(pid, "ExplorerTags.dll").is_none()
                            });
                        if need_attach {
                            st = attach_to_all_explorers(false);
                            on_status_updated();
                        } else {
                            st.attached_pids.retain(|pid| pids.contains(pid));
                        }
                    }
                }
            });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_trigger_immediate_reattach_wakes_condvar_immediately() {
        let handle = std::thread::spawn(|| {
            let start = std::time::Instant::now();
            let woken = wait_for_watcher_wakeup(Duration::from_secs(5));
            (woken, start.elapsed())
        });
        std::thread::sleep(Duration::from_millis(30));
        trigger_immediate_reattach();
        let (woken, elapsed) = handle.join().expect("join");
        assert!(woken, "watcher should have woken via Condvar signal");
        assert!(
            elapsed < Duration::from_secs(2),
            "watcher wake took too long: {elapsed:?}"
        );
    }
}
