//! Shared Explorer `FolderTypes` column-order management (`System.Size` right after
//! `System.ItemNameDisplay`, plus `System.Keywords`) and clean Explorer view reset.

use std::os::windows::process::CommandExt;
use std::process::Command;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use windows::core::{PCWSTR, PWSTR, Result};
use windows::Win32::Foundation::ERROR_NO_MORE_ITEMS;
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegEnumKeyExW, RegEnumValueW, RegOpenKeyExW,
    RegQueryValueExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_ALL_ACCESS,
    KEY_READ, REG_DWORD, REG_OPTION_NON_VOLATILE, REG_SZ, REG_VALUE_TYPE,
};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

static COLUMN_APPLY_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

fn column_apply_lock() -> &'static Mutex<()> {
    COLUMN_APPLY_LOCK.get_or_init(|| Mutex::new(()))
}

const DIR_FULL_DETAILS_SIZE_AFTER_NAME: &str =
    "prop:System.ItemNameDisplay;System.Size;ExplorerTags.ProjectTag;System.ItemDateModified;System.ItemType";
const DIR_FULL_DETAILS_DEFAULT: &str =
    "prop:System.ItemNameDisplay;ExplorerTags.ProjectTag;System.ItemDateModified;System.ItemType;System.Size";
const FILE_PREVIEW_DETAILS_SIZE_FIRST: &str =
    "prop:System.Size;*ExplorerTags.ProjectTag;System.DateModified;System.DateCreated;*System.StorageProviderState;*System.OfflineAvailability;*System.OfflineStatus;*System.SharedWith";
const FILE_PREVIEW_DETAILS_DEFAULT: &str =
    "prop:*ExplorerTags.ProjectTag;System.DateModified;System.Size;System.DateCreated;*System.StorageProviderState;*System.OfflineAvailability;*System.OfflineStatus;*System.SharedWith";
const FILE_FULL_DETAILS_SIZE_AFTER_NAME: &str =
    "prop:System.PropGroup.FileSystem;System.ItemNameDisplay;System.Size;*ExplorerTags.ProjectTag;System.ItemTypeText;System.ItemFolderPathDisplay;System.DateCreated;System.DateModified;System.FileAttributes;*System.StorageProviderState;*System.OfflineAvailability;*System.OfflineStatus;*System.SharedWith;*System.FileOwner;*System.ComputerName";
const FILE_FULL_DETAILS_DEFAULT: &str =
    "prop:System.PropGroup.FileSystem;System.ItemNameDisplay;*ExplorerTags.ProjectTag;System.ItemTypeText;System.ItemFolderPathDisplay;System.Size;System.DateCreated;System.DateModified;System.FileAttributes;*System.StorageProviderState;*System.OfflineAvailability;*System.OfflineStatus;*System.SharedWith;*System.FileOwner;*System.ComputerName";
const FILE_INFO_TIP: &str =
    "prop:System.ItemTypeText;*ExplorerTags.ProjectTag;System.Size;System.DateModified";

pub const SIZE_COLUMN_AFTER_NAME_REG_KEY: &str = "Software\\ExplorerTags";
pub const SIZE_COLUMN_AFTER_NAME_REG_VALUE: &str = "SizeColumnAfterName";

pub const FOLDER_TYPE_GUIDS: &[&str] = &[
    "{5c4f28b5-f869-4e84-8e60-f11db97c5cc7}", // Generic
    "{7d49d726-3c21-4f05-99aa-fdc2c9474656}", // Documents
    "{885a186e-a440-4ada-812b-db871b942259}", // Downloads
    "{b3690e58-e961-423b-b687-386ebfd83239}", // Pictures
    "{94d6ddcc-4a68-4175-a374-bd584a510b78}", // Music
    "{5fa96407-7e77-483c-ac93-691d05850de8}", // Videos
    "{4F01EBC5-2385-41f2-A28E-2C5C91FB56E0}", // StorageProviderGeneric
    "{DD61BD66-70E8-48dd-9655-65C5E1AAC2D1}", // StorageProviderDocuments
    "{da3f6866-35fe-4229-821a-26553a67fc18}", // Generic.LibraryFolder
    "{3f98a740-839c-4af7-8c36-5badfb33d5fd}", // Documents.LibraryFolder
];

/// Parses an Explorer `ColumnList` token such as `0(34)System.ItemNameDisplay`, `1System.Size`,
/// or `System.Keywords` into `(optional_width_with_parens, canonical_property_name)`.
fn parse_column_token(token: &str) -> (Option<&str>, &str) {
    let trimmed = token.trim();
    let without_vis = trimmed
        .strip_prefix('0')
        .or_else(|| trimmed.strip_prefix('1'))
        .unwrap_or(trimmed);
    if without_vis.starts_with('(') {
        if let Some(close_idx) = without_vis.find(')') {
            let width = &without_vis[..=close_idx];
            let prop = &without_vis[close_idx + 1..];
            return (Some(width), prop);
        }
    }
    (None, without_vis)
}

fn token_is_property(token: &str, canonical_name: &str) -> bool {
    parse_column_token(token)
        .1
        .eq_ignore_ascii_case(canonical_name)
}

/// Rewrites an Explorer `TopViews\*\ColumnList` `prop:...` string.
///
/// - When `size_after_name` is `true`, moves `System.Size` (preserving any `(N)` width prefix
///   and promoting hidden `1System.Size` to visible `0System.Size`, or inserting `0System.Size`
///   if absent) directly after `System.ItemNameDisplay`.
/// - When `enable_tags` is `true`, places `0System.Keywords` immediately after the last visible
///   (`0...`) column.
pub fn transform_column_list(col_list: &str, enable_tags: bool, size_after_name: bool) -> String {
    let Some(body) = col_list.strip_prefix("prop:") else {
        return col_list.to_string();
    };

    let mut items: Vec<String> = body
        .split(';')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .collect();

    if size_after_name {
        let existing_width: Option<String> = items
            .iter()
            .find(|s| token_is_property(s, "System.Size"))
            .and_then(|s| parse_column_token(s).0.map(ToString::to_string));

        items.retain(|s| !token_is_property(s, "System.Size"));

        let size_token = match existing_width {
            Some(w) => format!("0{w}System.Size"),
            None => "0System.Size".to_string(),
        };
        let insert_idx = items
            .iter()
            .position(|s| token_is_property(s, "System.ItemNameDisplay"))
            .map(|pos| pos + 1)
            .unwrap_or(0);
        items.insert(insert_idx, size_token);
    }

    if enable_tags {
        items.retain(|s| !token_is_property(s, "System.Keywords"));
        let insert_idx = items
            .iter()
            .rposition(|s| s.starts_with('0'))
            .map(|pos| pos + 1)
            .unwrap_or(0);
        items.insert(insert_idx, "0System.Keywords".to_string());
    }

    format!("prop:{}", items.join(";"))
}

/// Reads `HKCU\Software\ExplorerTags\SizeColumnAfterName` (`REG_DWORD`), defaulting to `true`
/// when absent.
pub fn read_size_column_after_name_pref() -> bool {
    let subkey_w: Vec<u16> = SIZE_COLUMN_AFTER_NAME_REG_KEY
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let val_w: Vec<u16> = SIZE_COLUMN_AFTER_NAME_REG_VALUE
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: Standard Win32 registry read on a NUL-terminated UTF-16 key and value name.
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey_w.as_ptr()),
            0,
            KEY_READ,
            &mut hkey,
        )
        .is_err()
        {
            return true;
        }
        let mut val_type = REG_VALUE_TYPE::default();
        let mut dword: u32 = 1;
        let mut len = std::mem::size_of::<u32>() as u32;
        let ok = RegQueryValueExW(
            hkey,
            PCWSTR(val_w.as_ptr()),
            None,
            Some(&mut val_type),
            Some(&mut dword as *mut u32 as *mut u8),
            Some(&mut len),
        )
        .is_ok()
            && val_type == REG_DWORD
            && len == std::mem::size_of::<u32>() as u32;
        let _ = RegCloseKey(hkey);
        if ok {
            dword != 0
        } else {
            true
        }
    }
}

/// Persists `HKCU\Software\ExplorerTags\SizeColumnAfterName` (`REG_DWORD`).
pub fn write_size_column_after_name_pref(enabled: bool) -> Result<()> {
    let subkey_w: Vec<u16> = SIZE_COLUMN_AFTER_NAME_REG_KEY
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let val_w: Vec<u16> = SIZE_COLUMN_AFTER_NAME_REG_VALUE
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let dword: u32 = u32::from(enabled);
    let bytes = dword.to_le_bytes();
    // SAFETY: Creating/opening a per-user HKCU registry key and writing a 4-byte REG_DWORD value.
    unsafe {
        let mut hkey = HKEY::default();
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey_w.as_ptr()),
            0,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_ALL_ACCESS,
            None,
            &mut hkey,
            None,
        )
        .ok()?;
        let res = RegSetValueExW(hkey, PCWSTR(val_w.as_ptr()), 0, REG_DWORD, Some(&bytes)).ok();
        let _ = RegCloseKey(hkey);
        res
    }
}

fn reg_set_string(root: HKEY, subkey: &str, value_name: &str, data: &str) -> Result<()> {
    let subkey_w: Vec<u16> = subkey.encode_utf16().chain(std::iter::once(0)).collect();
    let val_name_w: Vec<u16> = value_name
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let data_w: Vec<u16> = data.encode_utf16().chain(std::iter::once(0)).collect();

    // SAFETY: Writing NUL-terminated UTF-16 `REG_SZ` string to an open registry key.
    unsafe {
        let mut hkey = HKEY::default();
        RegCreateKeyExW(
            root,
            PCWSTR(subkey_w.as_ptr()),
            0,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_ALL_ACCESS,
            None,
            &mut hkey,
            None,
        )
        .ok()?;
        let bytes = std::slice::from_raw_parts(
            data_w.as_ptr() as *const u8,
            data_w.len() * std::mem::size_of::<u16>(),
        );
        let res = RegSetValueExW(
            hkey,
            if value_name.is_empty() {
                PCWSTR::null()
            } else {
                PCWSTR(val_name_w.as_ptr())
            },
            0,
            REG_SZ,
            Some(bytes),
        )
        .ok();
        let _ = RegCloseKey(hkey);
        res
    }
}

fn reg_get_string(root: HKEY, subkey: &str, value_name: &str) -> Option<String> {
    let subkey_w: Vec<u16> = subkey.encode_utf16().chain(std::iter::once(0)).collect();
    let val_w: Vec<u16> = value_name
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: Reading a `REG_SZ` value into a sized UTF-16 buffer.
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(root, PCWSTR(subkey_w.as_ptr()), 0, KEY_READ, &mut hkey).is_err() {
            return None;
        }
        let mut val_type = REG_VALUE_TYPE::default();
        let mut byte_len = 0u32;
        if RegQueryValueExW(
            hkey,
            PCWSTR(val_w.as_ptr()),
            None,
            Some(&mut val_type),
            None,
            Some(&mut byte_len),
        )
        .is_err()
            || byte_len == 0
            || val_type != REG_SZ
        {
            let _ = RegCloseKey(hkey);
            return None;
        }
        let mut buf = vec![0u16; (byte_len as usize).div_ceil(2)];
        let ok = RegQueryValueExW(
            hkey,
            PCWSTR(val_w.as_ptr()),
            None,
            Some(&mut val_type),
            Some(buf.as_mut_ptr() as *mut u8),
            Some(&mut byte_len),
        )
        .is_ok();
        let _ = RegCloseKey(hkey);
        if !ok {
            return None;
        }
        let nul = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Some(String::from_utf16_lossy(&buf[..nul]))
    }
}

fn reg_delete_tree(root: HKEY, subkey: &str) {
    let subkey_w: Vec<u16> = subkey.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: Deleting a per-user registry subtree identified by a NUL-terminated UTF-16 path.
    unsafe {
        let _ = RegDeleteTreeW(root, PCWSTR(subkey_w.as_ptr()));
    }
}

/// Recursively copies all values and subkeys from a read-only source key (`HKLM`) into a
/// writable destination key (`HKCU`).
///
/// # Safety
/// `src` and `dst` must be valid, open registry handles with `KEY_READ` and `KEY_ALL_ACCESS`
/// respectively.
pub unsafe fn copy_reg_tree_read_only(src: HKEY, dst: HKEY) {
    let mut val_idx = 0u32;
    loop {
        let mut name_buf = [0u16; 256];
        let mut name_len = name_buf.len() as u32;
        let mut val_type = 0u32;
        let mut data_len = 0u32;

        // SAFETY: Caller guarantees `src` is an open readable registry handle.
        let probe = unsafe {
            RegEnumValueW(
                src,
                val_idx,
                PWSTR(name_buf.as_mut_ptr()),
                &mut name_len,
                None,
                Some(&mut val_type),
                None,
                Some(&mut data_len),
            )
        };
        if probe.0 == ERROR_NO_MORE_ITEMS.0 {
            break;
        }
        if probe.is_ok() {
            let mut data = vec![0u8; data_len as usize];
            name_len = name_buf.len() as u32;
            // SAFETY: `data` has exact capacity `data_len` bytes queried in the probe call.
            let read_res = unsafe {
                RegEnumValueW(
                    src,
                    val_idx,
                    PWSTR(name_buf.as_mut_ptr()),
                    &mut name_len,
                    None,
                    Some(&mut val_type),
                    if data_len > 0 {
                        Some(data.as_mut_ptr())
                    } else {
                        None
                    },
                    Some(&mut data_len),
                )
            };
            if read_res.is_ok() {
                let val_name = if name_len == 0 {
                    PCWSTR::null()
                } else {
                    PCWSTR(name_buf.as_ptr())
                };
                // SAFETY: Copying raw typed bytes read from `src` into writable `dst`.
                let _ = unsafe {
                    RegSetValueExW(
                        dst,
                        val_name,
                        0,
                        REG_VALUE_TYPE(val_type),
                        if data_len > 0 {
                            Some(&data[..data_len as usize])
                        } else {
                            None
                        },
                    )
                };
            }
        }
        val_idx += 1;
    }

    let mut key_idx = 0u32;
    loop {
        let mut sub_buf = [0u16; 256];
        let mut sub_len = sub_buf.len() as u32;
        // SAFETY: Enumerating subkeys of valid open handle `src`.
        let res = unsafe {
            RegEnumKeyExW(
                src,
                key_idx,
                PWSTR(sub_buf.as_mut_ptr()),
                &mut sub_len,
                None,
                PWSTR::null(),
                None,
                None,
            )
        };
        if res.0 == ERROR_NO_MORE_ITEMS.0 || res.is_err() {
            break;
        }
        let mut sub_src = HKEY::default();
        // SAFETY: Opening enumerated child subkey under `src` and mirroring it into `dst`.
        unsafe {
            if RegOpenKeyExW(src, PCWSTR(sub_buf.as_ptr()), 0, KEY_READ, &mut sub_src).is_ok() {
                let mut sub_dst = HKEY::default();
                if RegCreateKeyExW(
                    dst,
                    PCWSTR(sub_buf.as_ptr()),
                    0,
                    PCWSTR::null(),
                    REG_OPTION_NON_VOLATILE,
                    KEY_ALL_ACCESS,
                    None,
                    &mut sub_dst,
                    None,
                )
                .is_ok()
                {
                    copy_reg_tree_read_only(sub_src, sub_dst);
                    let _ = RegCloseKey(sub_dst);
                }
                let _ = RegCloseKey(sub_src);
            }
        }
        key_idx += 1;
    }
}

/// Updates Explorer's `FullDetails` / `PreviewDetails` / `InfoTip` strings for directories,
/// folders, and files so the details pane matches the configured `SizeColumnAfterName` order.
pub fn apply_details_pane_column_order(size_after_name: bool) {
    let _guard = column_apply_lock().lock().ok();
    apply_details_pane_column_order_locked(size_after_name);
}

fn apply_details_pane_column_order_locked(size_after_name: bool) {
    let dir_details = if size_after_name {
        DIR_FULL_DETAILS_SIZE_AFTER_NAME
    } else {
        DIR_FULL_DETAILS_DEFAULT
    };
    let file_preview = if size_after_name {
        FILE_PREVIEW_DETAILS_SIZE_FIRST
    } else {
        FILE_PREVIEW_DETAILS_DEFAULT
    };
    let file_full = if size_after_name {
        FILE_FULL_DETAILS_SIZE_AFTER_NAME
    } else {
        FILE_FULL_DETAILS_DEFAULT
    };

    let _ = reg_set_string(
        HKEY_CURRENT_USER,
        "Software\\Classes\\Directory",
        "FullDetails",
        dir_details,
    );
    let _ = reg_set_string(
        HKEY_CURRENT_USER,
        "Software\\Classes\\Directory",
        "PreviewDetails",
        dir_details,
    );
    let _ = reg_set_string(
        HKEY_CURRENT_USER,
        "Software\\Classes\\Folder",
        "FullDetails",
        dir_details,
    );
    let _ = reg_set_string(
        HKEY_CURRENT_USER,
        "Software\\Classes\\*",
        "PreviewDetails",
        file_preview,
    );
    let _ = reg_set_string(
        HKEY_CURRENT_USER,
        "Software\\Classes\\*",
        "FullDetails",
        file_full,
    );
    let _ = reg_set_string(
        HKEY_CURRENT_USER,
        "Software\\Classes\\*",
        "InfoTip",
        FILE_INFO_TIP,
    );
}

/// Serializes concurrent Settings toggles by acquiring the column-apply mutex, re-reading the
/// latest persisted `SizeColumnAfterName` preference, and syncing both `FolderTypes` and details
/// pane (`FullDetails` / `PreviewDetails`) registry entries.
pub fn apply_latest_column_preferences() {
    let _guard = column_apply_lock().lock().ok();
    let size_after_name = read_size_column_after_name_pref();
    apply_folder_type_columns_locked(size_after_name);
    apply_details_pane_column_order_locked(size_after_name);
}

/// Copies Windows' pristine `HKLM\...\Explorer\FolderTypes\{guid}` templates to `HKCU` for all
/// 10 `FOLDER_TYPE_GUIDS`, enabling `System.Keywords` and optionally placing `System.Size`
/// right after `System.ItemNameDisplay`.
pub fn apply_folder_type_columns(size_after_name: bool) {
    let _guard = column_apply_lock().lock().ok();
    apply_folder_type_columns_locked(size_after_name);
}

fn apply_folder_type_columns_locked(size_after_name: bool) {
    for guid in FOLDER_TYPE_GUIDS {
        let ft_subkey = format!(
            "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\FolderTypes\\{guid}"
        );
        let ft_w: Vec<u16> = ft_subkey.encode_utf16().chain(std::iter::once(0)).collect();

        // SAFETY: Reading system FolderTypes template from HKLM and mirroring to HKCU.
        unsafe {
            let mut hklm_key = HKEY::default();
            if RegOpenKeyExW(
                HKEY_LOCAL_MACHINE,
                PCWSTR(ft_w.as_ptr()),
                0,
                KEY_READ,
                &mut hklm_key,
            )
            .is_err()
            {
                continue;
            }

            let mut hkcu_key = HKEY::default();
            let created = RegCreateKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(ft_w.as_ptr()),
                0,
                PCWSTR::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_ALL_ACCESS,
                None,
                &mut hkcu_key,
                None,
            );

            if created.is_ok() {
                copy_reg_tree_read_only(hklm_key, hkcu_key);
                let _ = RegCloseKey(hkcu_key);
                let _ = RegCloseKey(hklm_key);
            } else {
                let _ = RegCloseKey(hklm_key);
                continue;
            }

            let tv_subkey = format!("{ft_subkey}\\TopViews");
            let tv_w: Vec<u16> = tv_subkey.encode_utf16().chain(std::iter::once(0)).collect();
            let mut tv_key = HKEY::default();
            if RegOpenKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(tv_w.as_ptr()),
                0,
                KEY_READ,
                &mut tv_key,
            )
            .is_err()
            {
                continue;
            }

            let mut subkeys = Vec::new();
            let mut idx = 0u32;
            loop {
                let mut name_buf = [0u16; 256];
                let mut name_len = name_buf.len() as u32;
                let res = RegEnumKeyExW(
                    tv_key,
                    idx,
                    PWSTR(name_buf.as_mut_ptr()),
                    &mut name_len,
                    None,
                    PWSTR::null(),
                    None,
                    None,
                );
                if res.0 == ERROR_NO_MORE_ITEMS.0 || res.is_err() {
                    break;
                }
                subkeys.push(String::from_utf16_lossy(&name_buf[..name_len as usize]));
                idx += 1;
            }
            let _ = RegCloseKey(tv_key);

            for tv_name in subkeys {
                let leaf_subkey = format!("{tv_subkey}\\{tv_name}");
                if let Some(col_list) =
                    reg_get_string(HKEY_CURRENT_USER, &leaf_subkey, "ColumnList")
                {
                    let updated = transform_column_list(&col_list, true, size_after_name);
                    if updated != col_list {
                        let _ = reg_set_string(
                            HKEY_CURRENT_USER,
                            &leaf_subkey,
                            "ColumnList",
                            &updated,
                        );
                    }
                }
            }
        }
    }
}

/// Removes all `HKCU\...\Explorer\FolderTypes\{guid}` overrides installed by ExplorerVision.
pub fn remove_folder_type_overrides() {
    for guid in FOLDER_TYPE_GUIDS {
        reg_delete_tree(
            HKEY_CURRENT_USER,
            &format!(
                "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\FolderTypes\\{guid}"
            ),
        );
    }
}

/// Clears Windows Explorer's cached per-folder view state (`Bags`, `BagMRU`, `Streams\Defaults`)
/// so new `FolderTypes` column layouts apply to previously visited folders.
pub fn reset_explorer_folder_views_cache() {
    reg_delete_tree(
        HKEY_CURRENT_USER,
        "Software\\Classes\\Local Settings\\Software\\Microsoft\\Windows\\Shell\\Bags",
    );
    reg_delete_tree(
        HKEY_CURRENT_USER,
        "Software\\Classes\\Local Settings\\Software\\Microsoft\\Windows\\Shell\\BagMRU",
    );
    reg_delete_tree(
        HKEY_CURRENT_USER,
        "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Streams\\Defaults",
    );
}

/// Stops `explorer.exe`, persists the column preference, updates all 10 `FolderTypes`, clears
/// `Bags`/`BagMRU`/`Streams\Defaults`, and cleanly relaunches `explorer.exe` on `WinSta0\Default`.
pub fn restart_explorer_and_apply_folder_views(
    size_after_name: bool,
) -> std::result::Result<(), String> {
    let _ = Command::new("taskkill.exe")
        .args(["/f", "/im", "explorer.exe"])
        .creation_flags(CREATE_NO_WINDOW)
        .status();
    std::thread::sleep(Duration::from_millis(700));
    let _ = Command::new("taskkill.exe")
        .args(["/f", "/im", "explorer.exe"])
        .creation_flags(CREATE_NO_WINDOW)
        .status();
    std::thread::sleep(Duration::from_millis(350));

    let _ = write_size_column_after_name_pref(size_after_name);
    apply_folder_type_columns(size_after_name);
    apply_details_pane_column_order(size_after_name);
    reset_explorer_folder_views_cache();

    let windir = std::env::var("WINDIR").unwrap_or_else(|_| r"C:\Windows".to_string());
    let explorer_exe = format!("{}\\explorer.exe", windir.trim_end_matches('\\'));
    let task_name = "ExplorerTagsRestartShell";
    let tr_arg = format!("\"{explorer_exe}\"");

    let created = Command::new("schtasks.exe")
        .args([
            "/Create",
            "/TN",
            task_name,
            "/TR",
            &tr_arg,
            "/SC",
            "ONCE",
            "/ST",
            "00:00",
            "/IT",
            "/F",
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .status()
        .is_ok_and(|s| s.success());

    let launched_via_task = if created {
        let ran = Command::new("schtasks.exe")
            .args(["/Run", "/TN", task_name])
            .creation_flags(CREATE_NO_WINDOW)
            .status()
            .is_ok_and(|s| s.success());
        std::thread::sleep(Duration::from_millis(1200));
        let _ = Command::new("schtasks.exe")
            .args(["/Delete", "/TN", task_name, "/F"])
            .creation_flags(CREATE_NO_WINDOW)
            .status();
        ran
    } else {
        false
    };

    if !launched_via_task {
        Command::new(&explorer_exe)
            .spawn()
            .map_err(|e| format!("Не удалось перезапустить explorer.exe: {e}"))?;
        std::thread::sleep(Duration::from_millis(1000));
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_transform_column_list_moves_size_after_name_and_enables_tags() {
        let generic = "prop:0(34)System.ItemNameDisplay;0System.DateModified;0System.ItemTypeText;0System.Size;1System.DateCreated;1System.Keywords";
        assert_eq!(
            transform_column_list(generic, true, true),
            "prop:0(34)System.ItemNameDisplay;0System.Size;0System.DateModified;0System.ItemTypeText;0System.Keywords;1System.DateCreated"
        );
    }

    #[test]
    fn test_transform_column_list_preserves_size_width_and_promotes_hidden_size() {
        let with_width = "prop:0(34)System.ItemNameDisplay;0System.DateModified;0(14)System.Size;1System.Keywords";
        assert_eq!(
            transform_column_list(with_width, true, true),
            "prop:0(34)System.ItemNameDisplay;0(14)System.Size;0System.DateModified;0System.Keywords"
        );

        let hidden_size = "prop:0System.ItemNameDisplay;0System.ItemDate;0System.ItemTypeText;1System.Size;1System.Keywords";
        assert_eq!(
            transform_column_list(hidden_size, true, true),
            "prop:0System.ItemNameDisplay;0System.Size;0System.ItemDate;0System.ItemTypeText;0System.Keywords"
        );

        let hidden_size_width = "prop:0System.ItemNameDisplay;0System.ItemDate;1(16)System.Size";
        assert_eq!(
            transform_column_list(hidden_size_width, true, true),
            "prop:0System.ItemNameDisplay;0(16)System.Size;0System.ItemDate;0System.Keywords"
        );

        let absent_size = "prop:0System.ItemNameDisplay;0System.ItemDate;1System.DateCreated";
        assert_eq!(
            transform_column_list(absent_size, true, true),
            "prop:0System.ItemNameDisplay;0System.Size;0System.ItemDate;0System.Keywords;1System.DateCreated"
        );
    }

    #[test]
    fn test_transform_column_list_idempotent_and_toggle_off() {
        let generic = "prop:0(34)System.ItemNameDisplay;0System.DateModified;0System.ItemTypeText;0System.Size;1System.DateCreated;1System.Keywords";
        let once = transform_column_list(generic, true, true);
        let twice = transform_column_list(&once, true, true);
        assert_eq!(once, twice);

        let off = transform_column_list(generic, true, false);
        assert_eq!(
            off,
            "prop:0(34)System.ItemNameDisplay;0System.DateModified;0System.ItemTypeText;0System.Size;0System.Keywords;1System.DateCreated"
        );
    }
}
