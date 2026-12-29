use std::cell::Cell;
use std::collections::HashMap;
use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, Once, RwLock};
use std::time::{Duration, Instant};

use explorer_tags_core::{
    ensure_storage_symbols_resolved, extract_pe_rsds, load_cached_storage_offsets,
    merge_tag_lists, parse_tag_list, read_file_tags_fast, read_fx_snapshot, read_item_tags,
    send_broker_request, system_windows_storage_path, wait_for_fx_update, BrokerRequest,
    BrokerResponse, ExplorerFxSnapshot, StorageSymbolOffsets,
};
use minhook::MinHook;
use windows::core::{w, Interface, IUnknown, GUID, HRESULT, PCWSTR, PWSTR, VARIANT};
use windows::Win32::Foundation::{SysAllocString, S_OK};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::LibraryLoader::{
    GetModuleFileNameW, GetModuleHandleW, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32,
};
use windows::Win32::System::Variant::{
    InitVariantFromStringArray, VariantClear, VariantToStringAlloc, VariantToStringArrayAlloc,
};
use windows::Win32::UI::Shell::Common::{ITEMIDLIST, STRRET};
use windows::Win32::UI::Shell::PropertiesSystem::{
    IPropertyStore, IPropertyStoreFactory, PROPERTYKEY,
};
use windows::Win32::UI::Shell::{
    IShellFolder, IShellFolder2, SHGetIDListFromObject, SHGetPathFromIDListEx, StrRetToBufW,
    GPFIDL_DEFAULT, SHGDN_FORPARSING,
};

use crate::tag_overlay_store::{
    is_pkey_keywords, is_pkey_project_tag, TagOverlayPropertyStore, TagOverlayPropertyStoreFactory,
};

const PKEY_SIZE_FMTID: windows::core::GUID =
    windows::core::GUID::from_u128(0xB725F130_47EF_101A_A5F1_02608C9EEBAC);
const PKEY_SIZE_PID: u32 = 12;
const PDFF_ALWAYSKB: u32 = 0x0000_0004;
const SFGAO_FOLDER_FLAG: u32 = 0x2000_0000;

const VT_EMPTY: u16 = 0;
const VT_BSTR: u16 = 8;
const VT_UI8: u16 = 21;

#[repr(C)]
#[derive(Clone, Copy)]
struct RawPropVariant {
    vt: u16,
    w1: u16,
    w2: u16,
    w3: u16,
    uh_val: u64,
    pad: u64,
}

type CfsGetSizeFn = unsafe extern "system" fn(*mut c_void, *const c_void, *const c_void, *mut RawPropVariant) -> HRESULT;
type RecOpVoidFn = unsafe extern "system" fn(*mut c_void) -> HRESULT;
type ItemGetValueFn = unsafe extern "system" fn(*mut c_void, *const c_void, i32, *const PROPERTYKEY, *mut RawPropVariant, *mut i32) -> HRESULT;
type GetItemPropFn = unsafe extern "system" fn(*mut c_void, *mut c_void, *const c_void, i32, *const PROPERTYKEY, *mut i32, *mut RawPropVariant) -> HRESULT;
type MapColToScidFn = unsafe extern "system" fn(*mut c_void, u32, *mut PROPERTYKEY) -> HRESULT;
type GetDetailsExFn = unsafe extern "system" fn(*mut c_void, *const c_void, *const PROPERTYKEY, *mut RawPropVariant) -> HRESULT;
type CompareIdsFn = unsafe extern "system" fn(*mut c_void, isize, *const c_void, *const c_void) -> HRESULT;
type BindToObjectFn = unsafe extern "system" fn(*mut c_void, *const c_void, *mut c_void, *const GUID, *mut *mut c_void) -> HRESULT;

type PsFormatForDisplayAllocFn = unsafe extern "system" fn(*const PROPERTYKEY, *const RawPropVariant, u32, *mut *mut u16) -> HRESULT;
type PsFormatForDisplayFn = unsafe extern "system" fn(*const PROPERTYKEY, *const RawPropVariant, u32, *mut u16, u32) -> HRESULT;

static START_ONCE: Once = Once::new();
static HOOKS_INSTALLED: AtomicBool = AtomicBool::new(false);

static ORIG_CFS_GET_SIZE: AtomicUsize = AtomicUsize::new(0);
static ORIG_REC_PREPARE: AtomicUsize = AtomicUsize::new(0);
static ORIG_REC_DO: AtomicUsize = AtomicUsize::new(0);
static ORIG_ITEM_GET_VALUE: AtomicUsize = AtomicUsize::new(0);
static ORIG_GET_ITEM_PROP: AtomicUsize = AtomicUsize::new(0);
static FN_MAP_COL_TO_SCID: AtomicUsize = AtomicUsize::new(0);
static FN_GET_DETAILS_EX: AtomicUsize = AtomicUsize::new(0);
static ORIG_GET_DETAILS_EX: AtomicUsize = AtomicUsize::new(0);
static ORIG_COMPARE_IDS: AtomicUsize = AtomicUsize::new(0);
static ORIG_BIND_TO_OBJECT: AtomicUsize = AtomicUsize::new(0);

static ORIG_PS_FORMAT_ALLOC: AtomicUsize = AtomicUsize::new(0);
static ORIG_PS_FORMAT: AtomicUsize = AtomicUsize::new(0);

static LIVE_FX: std::sync::OnceLock<RwLock<ExplorerFxSnapshot>> = std::sync::OnceLock::new();
static LOCAL_SIZE_CACHE: std::sync::OnceLock<Mutex<HashMap<String, (u64, Instant)>>> = std::sync::OnceLock::new();

thread_local! {
    static IN_REC_PREPARE: Cell<bool> = const { Cell::new(false) };
    static IN_REC_DO: Cell<bool> = const { Cell::new(false) };
    static IN_ITEM_GET_VALUE_SIZE: Cell<bool> = const { Cell::new(false) };
    static IN_BIND_TO_OBJECT: Cell<bool> = const { Cell::new(false) };
}

fn live_fx_lock() -> &'static RwLock<ExplorerFxSnapshot> {
    LIVE_FX.get_or_init(|| RwLock::new(ExplorerFxSnapshot::default()))
}

pub fn live_fx_snapshot() -> ExplorerFxSnapshot {
    live_fx_lock()
        .read()
        .map(|g| g.clone())
        .unwrap_or_default()
}

fn size_cache_lock() -> &'static Mutex<HashMap<String, (u64, Instant)>> {
    LOCAL_SIZE_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

pub fn is_pinned_in_explorer() -> bool {
    HOOKS_INSTALLED.load(Ordering::SeqCst)
}

pub fn is_current_process_explorer() -> bool {
    let mut buf = [0u16; 1024];
    let len = unsafe { GetModuleFileNameW(None, &mut buf) } as usize;
    if len == 0 {
        return false;
    }
    let path = String::from_utf16_lossy(&buf[..len]);
    path.rsplit(['\\', '/'])
        .next()
        .map(|name| name.eq_ignore_ascii_case("explorer.exe"))
        .unwrap_or(false)
}

pub fn ensure_started_if_explorer() {
    if !is_current_process_explorer() {
        return;
    }
    START_ONCE.call_once(|| {
        let _ = std::thread::Builder::new()
            .name("ExplorerTags-InProcHooks".to_string())
            .spawn(hook_worker_main);
    });
}

#[no_mangle]
pub unsafe extern "system" fn ExplorerTagsStartHooks(_param: *mut c_void) -> u32 {
    ensure_started_if_explorer();
    0
}

fn refresh_live_fx_once() -> Option<ExplorerFxSnapshot> {
    match send_broker_request(&BrokerRequest::GetFxConfig, 150) {
        Some(BrokerResponse::FxConfig { config }) => {
            if let Ok(mut w) = live_fx_lock().write() {
                *w = config.clone();
            }
            Some(config)
        }
        _ => None,
    }
}

fn load_fx_from_disk_fallback() -> Option<ExplorerFxSnapshot> {
    #[derive(serde::Deserialize)]
    #[serde(default)]
    struct DiskFx {
        hide_focus_rect: bool,
        zebra_stripes: bool,
        zebra_opacity: u8,
        folder_size_enabled: bool,
        folder_sizes_in_system_column: bool,
        mix_folders_when_sorting: bool,
        skip_system_folders: bool,
        skip_network_drives: bool,
    }
    impl Default for DiskFx {
        fn default() -> Self {
            Self {
                hide_focus_rect: false,
                zebra_stripes: false,
                zebra_opacity: 10,
                folder_size_enabled: true,
                folder_sizes_in_system_column: true,
                mix_folders_when_sorting: false,
                skip_system_folders: true,
                skip_network_drives: true,
            }
        }
    }

    let p = explorer_tags_core::TagsStore::app_data_dir().join("explorer_fx.json");
    let text = std::fs::read_to_string(p).ok()?;
    let d: DiskFx = serde_json::from_str(&text).ok()?;
    let snap = ExplorerFxSnapshot {
        hide_focus_rect: d.hide_focus_rect,
        zebra_stripes: d.zebra_stripes,
        zebra_opacity: d.zebra_opacity,
        folder_sizes_in_system_column: d.folder_size_enabled && d.folder_sizes_in_system_column,
        mix_folders_when_sorting: d.mix_folders_when_sorting,
        skip_system_folders: d.skip_system_folders,
        skip_network_drives: d.skip_network_drives,
    };
    if let Ok(mut w) = live_fx_lock().write() {
        *w = snap.clone();
    }
    Some(snap)
}

fn resolve_storage_offsets_with_wait() -> Option<StorageSymbolOffsets> {
    let info = extract_pe_rsds(&system_windows_storage_path()).ok()?;
    if let Some(cached) = load_cached_storage_offsets(Some(&info.pdb_id)) {
        return Some(cached);
    }

    // Даём трею до 15 секунд завершить скачивание/разбор PDB при первом запуске
    for _ in 0..30 {
        std::thread::sleep(Duration::from_millis(500));
        if let Some(cached) = load_cached_storage_offsets(Some(&info.pdb_id)) {
            return Some(cached);
        }
    }

    ensure_storage_symbols_resolved().ok()
}

fn hook_worker_main() {
    crate::safety::install_shell_panic_hook();

    if let Some(snap) = read_fx_snapshot() {
        if let Ok(mut w) = live_fx_lock().write() {
            *w = snap;
        }
    } else if refresh_live_fx_once().is_none() {
        let _ = load_fx_from_disk_fallback();
    }

    let storage_offsets = resolve_storage_offsets_with_wait();
    unsafe {
        if let Some(offsets) = storage_offsets {
            install_storage_hooks(&offsets);
        }
        install_propsys_formatting_hooks();
        crate::visual_hooks::install_visual_hooks();
        crate::gdi_alpha::install_gdi_alpha_hooks();
        crate::explorer_glass::install_explorer_glass_hooks();
        crate::taskbar_glass::install_taskbar_glass_hooks();
        let _ = MinHook::enable_all_hooks();
    }

    HOOKS_INSTALLED.store(true, Ordering::SeqCst);
    crate::visual_hooks::refresh_all_explorer_windows();
    crate::explorer_glass::start_glass_watcher_thread();

    let mut last_snap = live_fx_snapshot();
    loop {
        // Block on the named Win32 FX change event (30s fallback for legacy tray or startup race) — 0% idle CPU.
        let _signaled = wait_for_fx_update(30_000);
        let next_opt = if let Some(snap) = read_fx_snapshot() {
            if snap != last_snap {
                if let Ok(mut w) = live_fx_lock().write() {
                    *w = snap.clone();
                }
                Some(snap)
            } else {
                None
            }
        } else {
            refresh_live_fx_once()
        };

        if let Some(next_snap) = next_opt {
            if next_snap.hide_focus_rect != last_snap.hide_focus_rect
                || next_snap.zebra_stripes != last_snap.zebra_stripes
                || next_snap.zebra_opacity != last_snap.zebra_opacity
            {
                last_snap = next_snap;
                crate::visual_hooks::refresh_all_explorer_windows();
            } else {
                last_snap = next_snap;
            }
        }
    }
}

unsafe fn install_storage_hooks(offsets: &StorageSymbolOffsets) {
    let base = match GetModuleHandleW(w!("windows.storage.dll"))
        .or_else(|_| LoadLibraryExW(w!("windows.storage.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32))
    {
        Ok(h) if !h.0.is_null() => h.0 as usize,
        _ => return,
    };

    if offsets.cfs_get_size_rva != 0 {
        let target = (base + offsets.cfs_get_size_rva as usize) as *mut c_void;
        if let Ok(orig) = MinHook::create_hook(target, cfs_get_size_hook as _) {
            ORIG_CFS_GET_SIZE.store(orig as usize, Ordering::SeqCst);
        }
    }

    if let Some(rva) = offsets.recursive_prepare_rva {
        let target = (base + rva as usize) as *mut c_void;
        if let Ok(orig) = MinHook::create_hook(target, recursive_prepare_hook as _) {
            ORIG_REC_PREPARE.store(orig as usize, Ordering::SeqCst);
        }
    }

    if let Some(rva) = offsets.recursive_do_rva {
        let target = (base + rva as usize) as *mut c_void;
        if let Ok(orig) = MinHook::create_hook(target, recursive_do_hook as _) {
            ORIG_REC_DO.store(orig as usize, Ordering::SeqCst);
        }
    }

    if let Some(rva) = offsets.cdef_item_get_value_rva {
        let target = (base + rva as usize) as *mut c_void;
        if let Ok(orig) = MinHook::create_hook(target, item_get_value_hook as _) {
            ORIG_ITEM_GET_VALUE.store(orig as usize, Ordering::SeqCst);
        }
    }

    if let Some(rva) = offsets.cdef_get_item_property_rva {
        let target = (base + rva as usize) as *mut c_void;
        if let Ok(orig) = MinHook::create_hook(target, get_item_property_hook as _) {
            ORIG_GET_ITEM_PROP.store(orig as usize, Ordering::SeqCst);
        }
    }

    if let Some(det_rva) = offsets.cfs_get_details_ex_rva {
        let det_target = (base + det_rva as usize) as *mut c_void;
        if let Ok(orig) = MinHook::create_hook(det_target, cfs_get_details_ex_hook as _) {
            ORIG_GET_DETAILS_EX.store(orig as usize, Ordering::SeqCst);
            FN_GET_DETAILS_EX.store(orig as usize, Ordering::SeqCst);
        } else {
            FN_GET_DETAILS_EX.store(base + det_rva as usize, Ordering::SeqCst);
        }
    }

    if let (Some(map_rva), Some(cmp_rva)) = (
        offsets.cfs_map_column_to_scid_rva,
        offsets.cfs_compare_ids_rva,
    ) {
        if FN_GET_DETAILS_EX.load(Ordering::SeqCst) != 0 {
            FN_MAP_COL_TO_SCID.store(base + map_rva as usize, Ordering::SeqCst);
            let target = (base + cmp_rva as usize) as *mut c_void;
            if let Ok(orig) = MinHook::create_hook(target, cfs_compare_ids_hook as _) {
                ORIG_COMPARE_IDS.store(orig as usize, Ordering::SeqCst);
            }
        }
    }

    if let Some(bind_rva) = offsets.cfs_bind_to_object_rva {
        let target = (base + bind_rva as usize) as *mut c_void;
        if let Ok(orig) = MinHook::create_hook(target, cfs_bind_to_object_hook as _) {
            ORIG_BIND_TO_OBJECT.store(orig as usize, Ordering::SeqCst);
        }
    }
}

unsafe fn install_propsys_formatting_hooks() {
    let _ = LoadLibraryExW(w!("propsys.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32);
    if let Ok(orig) = MinHook::create_hook_api(
        "propsys.dll",
        "PSFormatForDisplayAlloc",
        ps_format_for_display_alloc_hook as _,
    ) {
        ORIG_PS_FORMAT_ALLOC.store(orig as usize, Ordering::SeqCst);
    }
    if let Ok(orig) = MinHook::create_hook_api(
        "propsys.dll",
        "PSFormatForDisplay",
        ps_format_for_display_hook as _,
    ) {
        ORIG_PS_FORMAT.store(orig as usize, Ordering::SeqCst);
    }
}

fn is_pkey_size(key: &PROPERTYKEY) -> bool {
    key.fmtid == PKEY_SIZE_FMTID && key.pid == PKEY_SIZE_PID
}

fn query_cached_or_broker_size(path: &str) -> Option<u64> {
    let key = path.trim_end_matches('\\').to_ascii_lowercase();
    if let Ok(cache) = size_cache_lock().lock() {
        if let Some((bytes, ts)) = cache.get(&key) {
            if ts.elapsed() < Duration::from_millis(350) {
                return Some(*bytes);
            }
        }
    }

    match send_broker_request(
        &BrokerRequest::GetFolderSize {
            path: path.to_string(),
            allow_walk: false,
        },
        120,
    ) {
        Some(BrokerResponse::FolderSize {
            found: true,
            pending,
            result: Some(res),
        }) => {
            if !pending {
                if let Ok(mut cache) = size_cache_lock().lock() {
                    if cache.len() > 512 {
                        cache.clear();
                    }
                    cache.insert(key, (res.bytes, Instant::now()));
                }
            }
            Some(res.bytes)
        }
        _ => None,
    }
}

unsafe fn get_child_folder_path(p_cfs_folder: *mut c_void, itemid_child: *const c_void) -> Option<String> {
    if p_cfs_folder.is_null() || itemid_child.is_null() {
        return None;
    }
    let unk = IUnknown::from_raw_borrowed(&p_cfs_folder)?;
    let sf2: IShellFolder2 = unk.cast().ok()?;
    let child_sf2: IShellFolder2 = sf2
        .BindToObject::<_, IShellFolder2>(itemid_child as *const ITEMIDLIST, None::<&windows::Win32::System::Com::IBindCtx>)
        .ok()?;

    let pidl = SHGetIDListFromObject(&child_sf2).ok()?;
    let mut buf = vec![0u16; 1024];
    let ok = SHGetPathFromIDListEx(pidl, &mut buf, GPFIDL_DEFAULT).as_bool();
    CoTaskMemFree(Some(pidl as *const c_void));
    if !ok {
        return None;
    }
    let nul = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let path = String::from_utf16_lossy(&buf[..nul]);
    Some(path.strip_prefix(r"\\?\").unwrap_or(&path).to_string())
}

unsafe extern "system" fn cfs_get_size_hook(
    p_cfs_folder: *mut c_void,
    itemid_child: *const c_void,
    id_folder: *const c_void,
    prop_variant: *mut RawPropVariant,
) -> HRESULT {
    let orig_addr = ORIG_CFS_GET_SIZE.load(Ordering::Relaxed);
    let orig: CfsGetSizeFn = std::mem::transmute(orig_addr);
    let hr = orig(p_cfs_folder, itemid_child, id_folder, prop_variant);

    if IN_REC_PREPARE.with(|c| c.get())
        || IN_REC_DO.with(|c| c.get())
        || hr != S_OK
        || prop_variant.is_null()
        || (*prop_variant).vt != VT_EMPTY
    {
        return hr;
    }

    if !live_fx_snapshot().folder_sizes_in_system_column {
        return hr;
    }

    if let Some(folder_path) = get_child_folder_path(p_cfs_folder, itemid_child) {
        if let Some(bytes) = query_cached_or_broker_size(&folder_path) {
            (*prop_variant).vt = VT_UI8;
            (*prop_variant).w1 = 0;
            (*prop_variant).w2 = 0;
            (*prop_variant).w3 = 0;
            (*prop_variant).uh_val = bytes;
        }
    }

    S_OK
}

unsafe extern "system" fn recursive_prepare_hook(p_this: *mut c_void) -> HRESULT {
    let orig: RecOpVoidFn = std::mem::transmute(ORIG_REC_PREPARE.load(Ordering::Relaxed));
    IN_REC_PREPARE.with(|c| c.set(true));
    let hr = orig(p_this);
    IN_REC_PREPARE.with(|c| c.set(false));
    hr
}

unsafe extern "system" fn recursive_do_hook(p_this: *mut c_void) -> HRESULT {
    let orig: RecOpVoidFn = std::mem::transmute(ORIG_REC_DO.load(Ordering::Relaxed));
    IN_REC_DO.with(|c| c.set(true));
    let hr = orig(p_this);
    IN_REC_DO.with(|c| c.set(false));
    hr
}

unsafe extern "system" fn item_get_value_hook(
    p_this: *mut c_void,
    item_key: *const c_void,
    value_access_mode: i32,
    key: *const PROPERTYKEY,
    prop_variant: *mut RawPropVariant,
    value_state: *mut i32,
) -> HRESULT {
    let orig: ItemGetValueFn = std::mem::transmute(ORIG_ITEM_GET_VALUE.load(Ordering::Relaxed));
    let prev = IN_ITEM_GET_VALUE_SIZE.with(|c| c.get());
    let is_size = !key.is_null() && is_pkey_size(&*key);
    IN_ITEM_GET_VALUE_SIZE.with(|c| c.set(is_size));
    let hr = orig(p_this, item_key, value_access_mode, key, prop_variant, value_state);
    IN_ITEM_GET_VALUE_SIZE.with(|c| c.set(prev));
    hr
}

unsafe extern "system" fn get_item_property_hook(
    p_this: *mut c_void,
    item_store: *mut c_void,
    item_key: *const c_void,
    gip_type: i32,
    key: *const PROPERTYKEY,
    dirty: *mut i32,
    prop_variant: *mut RawPropVariant,
) -> HRESULT {
    let orig: GetItemPropFn = std::mem::transmute(ORIG_GET_ITEM_PROP.load(Ordering::Relaxed));
    let hr = orig(p_this, item_store, item_key, gip_type, key, dirty, prop_variant);

    const GIP_EXTRACT: i32 = 0;
    let in_size = IN_ITEM_GET_VALUE_SIZE.with(|c| c.get());
    let is_dirty = !dirty.is_null() && *dirty != 0;
    if !in_size
        || gip_type == GIP_EXTRACT
        || (hr.is_ok() && !is_dirty)
        || key.is_null()
        || !is_pkey_size(&*key)
    {
        return hr;
    }

    if !prop_variant.is_null() {
        let _ = windows::Win32::System::Com::StructuredStorage::PropVariantClear(prop_variant as *mut _);
    }
    let next_hr = orig(p_this, item_store, item_key, GIP_EXTRACT, key, std::ptr::null_mut(), prop_variant);
    if next_hr.is_ok() && !dirty.is_null() {
        *dirty = 0;
    }
    next_hr
}

unsafe extern "system" fn ps_format_for_display_alloc_hook(
    key: *const PROPERTYKEY,
    propvar: *const RawPropVariant,
    pdff: u32,
    ppsz_display: *mut *mut u16,
) -> HRESULT {
    let orig: PsFormatForDisplayAllocFn =
        std::mem::transmute(ORIG_PS_FORMAT_ALLOC.load(Ordering::Relaxed));
    let mut flags = pdff;
    if !key.is_null() && is_pkey_size(&*key) && (flags & PDFF_ALWAYSKB) != 0 {
        flags &= !PDFF_ALWAYSKB;
    }
    orig(key, propvar, flags, ppsz_display)
}

unsafe extern "system" fn ps_format_for_display_hook(
    key: *const PROPERTYKEY,
    propvar: *const RawPropVariant,
    pdff: u32,
    pwsz_text: *mut u16,
    cch_text: u32,
) -> HRESULT {
    let orig: PsFormatForDisplayFn = std::mem::transmute(ORIG_PS_FORMAT.load(Ordering::Relaxed));
    let mut flags = pdff;
    if !key.is_null() && is_pkey_size(&*key) && (flags & PDFF_ALWAYSKB) != 0 {
        flags &= !PDFF_ALWAYSKB;
    }
    orig(key, propvar, flags, pwsz_text, cch_text)
}

unsafe fn is_child_folder(p_cfs_folder: *mut c_void, itemid: *const c_void) -> Option<bool> {
    let unk = IUnknown::from_raw_borrowed(&p_cfs_folder)?;
    let sf: IShellFolder = unk.cast().ok()?;
    let pidls = [itemid as *const ITEMIDLIST];
    let mut attrs = SFGAO_FOLDER_FLAG;
    if sf.GetAttributesOf(&pidls, &mut attrs).is_err() {
        return None;
    }
    Some((attrs & SFGAO_FOLDER_FLAG) != 0)
}

unsafe extern "system" fn cfs_compare_ids_hook(
    p_cfs_folder: *mut c_void,
    column: isize,
    itemid1: *const c_void,
    itemid2: *const c_void,
) -> HRESULT {
    let orig: CompareIdsFn = std::mem::transmute(ORIG_COMPARE_IDS.load(Ordering::Relaxed));
    let snap = live_fx_snapshot();
    let map_addr = FN_MAP_COL_TO_SCID.load(Ordering::Relaxed);
    let det_addr = FN_GET_DETAILS_EX.load(Ordering::Relaxed);

    if itemid1.is_null() || itemid2.is_null() || map_addr == 0 || det_addr == 0 {
        return orig(p_cfs_folder, column, itemid1, itemid2);
    }

    let map_fn: MapColToScidFn = std::mem::transmute(map_addr);
    let det_fn: GetDetailsExFn = std::mem::transmute(det_addr);

    let mut col_key = PROPERTYKEY::default();
    if map_fn(p_cfs_folder, (column as usize & 0xFFFF) as u32, &mut col_key).is_err()
        || !is_pkey_size(&col_key)
    {
        return orig(p_cfs_folder, column, itemid1, itemid2);
    }

    if !snap.mix_folders_when_sorting {
        let dir1 = is_child_folder(p_cfs_folder, itemid1);
        let dir2 = is_child_folder(p_cfs_folder, itemid2);
        // При раздельной сортировке сравниваем размеры только внутри пары «папка-папка»;
        // пары «папка-файл» и «файл-файл» оставляем стандартному Проводнику.
        if dir1 != Some(true) || dir2 != Some(true) {
            return orig(p_cfs_folder, column, itemid1, itemid2);
        }
    }

    let mut v1: RawPropVariant = std::mem::zeroed();
    let mut v2: RawPropVariant = std::mem::zeroed();
    let ok1 = det_fn(p_cfs_folder, itemid1, &col_key, &mut v1).is_ok() && v1.vt == VT_UI8;
    let ok2 = det_fn(p_cfs_folder, itemid2, &col_key, &mut v2).is_ok() && v2.vt == VT_UI8;
    let s1 = v1.uh_val;
    let s2 = v2.uh_val;
    let _ = VariantClear(&mut v1 as *mut RawPropVariant as *mut _);
    let _ = VariantClear(&mut v2 as *mut RawPropVariant as *mut _);

    match (ok1, ok2) {
        (true, true) => {
            if s1 > s2 {
                HRESULT(1)
            } else if s1 < s2 {
                HRESULT(0xFFFF)
            } else {
                orig(p_cfs_folder, column, itemid1, itemid2)
            }
        }
        (true, false) => HRESULT(1),
        (false, true) => HRESULT(0xFFFF),
        (false, false) => orig(p_cfs_folder, column, itemid1, itemid2),
    }
}

unsafe fn get_child_fs_path(p_cfs_folder: *mut c_void, itemid_child: *const c_void) -> Option<String> {
    if p_cfs_folder.is_null() || itemid_child.is_null() {
        return None;
    }
    let unk = IUnknown::from_raw_borrowed(&p_cfs_folder)?;
    let sf: IShellFolder = unk.cast().ok()?;
    let mut strret = STRRET::default();
    if sf
        .GetDisplayNameOf(itemid_child as *const ITEMIDLIST, SHGDN_FORPARSING, &mut strret)
        .is_err()
    {
        return None;
    }
    let mut buf = [0u16; 1024];
    if StrRetToBufW(&mut strret, Some(itemid_child as *const ITEMIDLIST), &mut buf).is_err() {
        return None;
    }
    let nul = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let path = String::from_utf16_lossy(&buf[..nul]);
    if path.is_empty() || path.starts_with("::") {
        return None;
    }
    Some(path.strip_prefix(r"\\?\").unwrap_or(&path).to_string())
}

unsafe fn extract_variant_strings(var: *const RawPropVariant) -> Vec<String> {
    if var.is_null() || (*var).vt == VT_EMPTY {
        return Vec::new();
    }
    let v = &*(var as *const VARIANT);
    let mut ppsz: *mut PWSTR = std::ptr::null_mut();
    let mut count: u32 = 0;
    if VariantToStringArrayAlloc(v, &mut ppsz, &mut count).is_ok() && !ppsz.is_null() {
        let mut out = Vec::with_capacity(count as usize);
        let slice = std::slice::from_raw_parts(ppsz, count as usize);
        for &pw in slice {
            if !pw.is_null() {
                if let Ok(s) = pw.to_string() {
                    for part in parse_tag_list(&s) {
                        if !out.contains(&part) {
                            out.push(part);
                        }
                    }
                }
                CoTaskMemFree(Some(pw.0 as *const c_void));
            }
        }
        CoTaskMemFree(Some(ppsz as *const c_void));
        return out;
    }

    if let Ok(pw) = VariantToStringAlloc(v) {
        if !pw.is_null() {
            let out = pw
                .to_string()
                .map(|s| parse_tag_list(&s))
                .unwrap_or_default();
            CoTaskMemFree(Some(pw.0 as *const c_void));
            return out;
        }
    }
    Vec::new()
}

unsafe fn write_tags_to_variant(prop_var: *mut RawPropVariant, tags: &[String]) -> bool {
    let wides: Vec<Vec<u16>> = tags
        .iter()
        .map(|t| t.encode_utf16().chain(std::iter::once(0)).collect())
        .collect();
    let ptrs: Vec<PCWSTR> = wides.iter().map(|w| PCWSTR(w.as_ptr())).collect();
    if let Ok(variant) = InitVariantFromStringArray(&ptrs) {
        let _ = VariantClear(prop_var as *mut _);
        std::ptr::copy_nonoverlapping(
            &variant as *const VARIANT as *const RawPropVariant,
            prop_var,
            1,
        );
        std::mem::forget(variant);
        return true;
    }

    let joined = tags.join("; ");
    let wide: Vec<u16> = joined.encode_utf16().chain(std::iter::once(0)).collect();
    let bstr = SysAllocString(PCWSTR(wide.as_ptr()));
    if !bstr.is_empty() {
        let _ = VariantClear(prop_var as *mut _);
        (*prop_var).vt = VT_BSTR;
        (*prop_var).w1 = 0;
        (*prop_var).w2 = 0;
        (*prop_var).w3 = 0;
        (*prop_var).uh_val = bstr.into_raw() as u64;
        return true;
    }
    false
}

unsafe extern "system" fn cfs_bind_to_object_hook(
    p_cfs_folder: *mut c_void,
    pidl: *const c_void,
    pbc: *mut c_void,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> HRESULT {
    let orig: BindToObjectFn = std::mem::transmute(ORIG_BIND_TO_OBJECT.load(Ordering::Relaxed));
    let hr = orig(p_cfs_folder, pidl, pbc, riid, ppv);

    if IN_BIND_TO_OBJECT.with(|c| c.get())
        || riid.is_null()
        || ppv.is_null()
        || pidl.is_null()
    {
        return hr;
    }

    let target_iid = &*riid;
    let is_factory = *target_iid == IPropertyStoreFactory::IID;
    let is_store = *target_iid == IPropertyStore::IID;
    if !is_factory && !is_store {
        return hr;
    }

    IN_BIND_TO_OBJECT.with(|c| c.set(true));
    let result = (|| -> Option<HRESULT> {
        if is_child_folder(p_cfs_folder, pidl) != Some(false) {
            return None;
        }
        let path = get_child_fs_path(p_cfs_folder, pidl)?;
        let path_buf = PathBuf::from(&path);

        if hr.is_ok() && !(*ppv).is_null() {
            if is_factory {
                let inner = IPropertyStoreFactory::from_raw(*ppv);
                let wrapper: IUnknown =
                    TagOverlayPropertyStoreFactory::new(inner, path_buf).into();
                *ppv = std::ptr::null_mut();
                return Some(wrapper.query(target_iid, ppv));
            } else {
                let inner = IPropertyStore::from_raw(*ppv);
                let wrapper: IUnknown =
                    TagOverlayPropertyStore::new(Some(inner), path_buf).into();
                *ppv = std::ptr::null_mut();
                return Some(wrapper.query(target_iid, ppv));
            }
        }

        if hr.is_err() && is_store && !read_file_tags_fast(&path_buf).is_empty() {
            let wrapper: IUnknown = TagOverlayPropertyStore::new(None, path_buf).into();
            *ppv = std::ptr::null_mut();
            return Some(wrapper.query(target_iid, ppv));
        }

        None
    })();
    IN_BIND_TO_OBJECT.with(|c| c.set(false));

    result.unwrap_or(hr)
}

unsafe extern "system" fn cfs_get_details_ex_hook(
    p_cfs_folder: *mut c_void,
    itemid: *const c_void,
    scid: *const PROPERTYKEY,
    prop_var: *mut RawPropVariant,
) -> HRESULT {
    let orig: GetDetailsExFn = std::mem::transmute(ORIG_GET_DETAILS_EX.load(Ordering::Relaxed));
    let hr = orig(p_cfs_folder, itemid, scid, prop_var);
    if scid.is_null() || prop_var.is_null() {
        return hr;
    }
    let key = &*scid;
    let is_proj = is_pkey_project_tag(key);
    let is_kw = is_pkey_keywords(key);
    if !is_proj && !is_kw {
        return hr;
    }
    if is_proj && hr.is_ok() && (*prop_var).vt != VT_EMPTY {
        return hr;
    }

    let Some(item_path) = get_child_fs_path(p_cfs_folder, itemid) else {
        return hr;
    };
    let our_tags = read_item_tags(&item_path);
    if our_tags.is_empty() {
        return hr;
    }

    let final_tags = if is_kw && hr.is_ok() && (*prop_var).vt != VT_EMPTY {
        let native_tags = extract_variant_strings(prop_var);
        merge_tag_lists(&native_tags, &our_tags)
    } else {
        our_tags
    };

    if !final_tags.is_empty() && write_tags_to_variant(prop_var, &final_tags) {
        return S_OK;
    }

    hr
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::core::{PROPVARIANT, VARIANT};

    #[test]
    fn test_raw_propvariant_matches_windows_abi_size() {
        assert_eq!(std::mem::size_of::<RawPropVariant>(), std::mem::size_of::<PROPVARIANT>());
        assert_eq!(std::mem::size_of::<RawPropVariant>(), std::mem::size_of::<VARIANT>());
    }
}
