use std::ffi::{CStr, OsStr};
use std::os::windows::ffi::OsStrExt;

use windows::core::PCWSTR;
use windows::Win32::System::Diagnostics::Debug::{
    IMAGE_DIRECTORY_ENTRY_IMPORT, IMAGE_NT_HEADERS64,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{
    VirtualProtect, PAGE_PROTECTION_FLAGS, PAGE_READWRITE,
};
use windows::Win32::System::SystemServices::{
    IMAGE_DOS_HEADER, IMAGE_DOS_SIGNATURE, IMAGE_IMPORT_BY_NAME, IMAGE_IMPORT_DESCRIPTOR,
    IMAGE_NT_SIGNATURE, IMAGE_ORDINAL_FLAG64,
};
use windows::Win32::System::WindowsProgramming::IMAGE_THUNK_DATA64;

#[derive(Debug, Clone, Copy)]
pub struct IatPatch {
    pub slot: *mut usize,
    pub original: usize,
}

unsafe impl Send for IatPatch {}
unsafe impl Sync for IatPatch {}

fn to_wide_null(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
}

pub unsafe fn install_iat_hook(
    module_name: &str,
    import_dll: &str,
    fn_name: &str,
    detour: usize,
) -> Option<IatPatch> {
    let mod_w = to_wide_null(module_name);
    let hmod = GetModuleHandleW(PCWSTR(mod_w.as_ptr())).ok()?;
    let base = hmod.0 as usize;
    if base == 0 {
        return None;
    }

    let dos = &*(base as *const IMAGE_DOS_HEADER);
    if dos.e_magic != IMAGE_DOS_SIGNATURE {
        return None;
    }

    let nt = &*((base + dos.e_lfanew as usize) as *const IMAGE_NT_HEADERS64);
    if nt.Signature != IMAGE_NT_SIGNATURE {
        return None;
    }

    let import_dir = nt.OptionalHeader.DataDirectory[IMAGE_DIRECTORY_ENTRY_IMPORT.0 as usize];
    if import_dir.VirtualAddress == 0 || import_dir.Size == 0 {
        return None;
    }

    let mut desc = (base + import_dir.VirtualAddress as usize) as *const IMAGE_IMPORT_DESCRIPTOR;
    while (*desc).Name != 0 {
        let dll_name_ptr = (base + (*desc).Name as usize) as *const i8;
        if let Ok(dll_name) = CStr::from_ptr(dll_name_ptr).to_str() {
            if import_dll.is_empty() || dll_name.eq_ignore_ascii_case(import_dll) {
                let orig_thunk_rva = (*desc).Anonymous.OriginalFirstThunk;
                let first_thunk_rva = (*desc).FirstThunk;
                if orig_thunk_rva != 0 && first_thunk_rva != 0 {
                    let mut orig_thunk =
                        (base + orig_thunk_rva as usize) as *const IMAGE_THUNK_DATA64;
                    let mut iat_thunk =
                        (base + first_thunk_rva as usize) as *mut IMAGE_THUNK_DATA64;

                    while (*orig_thunk).u1.AddressOfData != 0 {
                        let ordinal = (*orig_thunk).u1.Ordinal;
                        if (ordinal & IMAGE_ORDINAL_FLAG64) == 0 {
                            let by_name = (base + ((*orig_thunk).u1.AddressOfData as usize))
                                as *const IMAGE_IMPORT_BY_NAME;
                            let name_ptr = (*by_name).Name.as_ptr() as *const i8;
                            if let Ok(name) = CStr::from_ptr(name_ptr).to_str() {
                                if name == fn_name {
                                    let slot = &mut (*iat_thunk).u1.Function as *mut u64 as *mut usize;
                                    let original = std::ptr::read_volatile(slot);
                                    if original == detour {
                                        return Some(IatPatch { slot, original });
                                    }
                                    let mut old_protect = PAGE_PROTECTION_FLAGS(0);
                                    if VirtualProtect(
                                        slot as *const core::ffi::c_void,
                                        std::mem::size_of::<usize>(),
                                        PAGE_READWRITE,
                                        &mut old_protect,
                                    )
                                    .is_ok()
                                    {
                                        std::ptr::write_volatile(slot, detour);
                                        let mut dummy = PAGE_PROTECTION_FLAGS(0);
                                        let _ = VirtualProtect(
                                            slot as *const core::ffi::c_void,
                                            std::mem::size_of::<usize>(),
                                            old_protect,
                                            &mut dummy,
                                        );
                                        return Some(IatPatch { slot, original });
                                    }
                                    return None;
                                }
                            }
                        }
                        orig_thunk = orig_thunk.add(1);
                        iat_thunk = iat_thunk.add(1);
                    }
                }
            }
        }
        desc = desc.add(1);
    }

    None
}

pub unsafe fn restore_iat_hook(patch: &IatPatch) {
    if patch.slot.is_null() || patch.original == 0 {
        return;
    }
    let mut old_protect = PAGE_PROTECTION_FLAGS(0);
    if VirtualProtect(
        patch.slot as *const core::ffi::c_void,
        std::mem::size_of::<usize>(),
        PAGE_READWRITE,
        &mut old_protect,
    )
    .is_ok()
    {
        std::ptr::write_volatile(patch.slot, patch.original);
        let mut dummy = PAGE_PROTECTION_FLAGS(0);
        let _ = VirtualProtect(
            patch.slot as *const core::ffi::c_void,
            std::mem::size_of::<usize>(),
            old_protect,
            &mut dummy,
        );
    }
}
