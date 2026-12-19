use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, Once, OnceLock};
use std::time::Duration;

use explorer_tags_core::{
    ensure_storage_symbols_resolved, extract_pe_rsds, load_cached_storage_offsets,
    system_windows_storage_path,
};
use windows::core::{w, PCSTR, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, FreeLibrary, HANDLE, HMODULE};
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
    CreateRemoteThread, GetExitCodeProcess, OpenProcess, WaitForSingleObject,
    LPTHREAD_START_ROUTINE, PROCESS_CREATE_THREAD, PROCESS_QUERY_INFORMATION,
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
        let _ = std::thread::Builder::new()
            .name("ExplorerTags-HookWatcher".to_string())
            .spawn(move || {
                let mut st = attach_to_all_explorers(true);
                on_status_updated();
                let mut last_full_scan = std::time::Instant::now();

                loop {
                    std::thread::sleep(Duration::from_secs(1));

                    let pids = list_explorer_pids();
                    let all_alive = !st.attached_pids.is_empty()
                        && st.attached_pids.iter().all(|&pid| is_pid_alive(pid));
                    let has_new_pid = pids.iter().any(|pid| !st.attached_pids.contains(pid));
                    let periodic_due = last_full_scan.elapsed() >= Duration::from_secs(30);

                    if !all_alive || has_new_pid || periodic_due {
                        last_full_scan = std::time::Instant::now();
                        let need_attach = has_new_pid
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
