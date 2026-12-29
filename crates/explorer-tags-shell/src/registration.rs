use std::path::PathBuf;
use explorer_tags_core::{
    apply_folder_type_columns, read_size_column_after_name_pref, remove_folder_type_overrides,
};
#[cfg(test)]
use explorer_tags_core::{copy_reg_tree_read_only, transform_column_list};
use windows::core::{PCWSTR, Result, HRESULT};
use windows::Win32::Foundation::{HMODULE, S_OK};
use windows::Win32::System::LibraryLoader::GetModuleFileNameW;
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegDeleteValueW, RegOpenKeyExW, RegSetValueExW,
    HKEY, HKEY_CURRENT_USER, KEY_ALL_ACCESS, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ,
};
#[cfg(test)]
use windows::Win32::System::Registry::{
    RegQueryValueExW, HKEY_LOCAL_MACHINE, KEY_READ, REG_VALUE_TYPE,
};
use windows::Win32::UI::Shell::PropertiesSystem::{
    PSRegisterPropertySchema, PSUnregisterPropertySchema,
};

const MENU_CLSID_STR: &str = "{A1B2C3D4-1111-4444-8888-E5F6A7B8C9D0}";
const PROP_CLSID_STR: &str = "{A1B2C3D4-2222-4444-8888-E5F6A7B8C9D1}";

const FILE_PREVIEW_DETAILS_DEFAULT: &str = "prop:*ExplorerTags.ProjectTag;System.DateModified;System.Size;System.DateCreated;*System.StorageProviderState;*System.OfflineAvailability;*System.OfflineStatus;*System.SharedWith";
const FILE_PREVIEW_DETAILS_SIZE_FIRST: &str = "prop:System.Size;*ExplorerTags.ProjectTag;System.DateModified;System.DateCreated;*System.StorageProviderState;*System.OfflineAvailability;*System.OfflineStatus;*System.SharedWith";
const FILE_FULL_DETAILS_DEFAULT: &str = "prop:System.PropGroup.FileSystem;System.ItemNameDisplay;*ExplorerTags.ProjectTag;System.ItemTypeText;System.ItemFolderPathDisplay;System.Size;System.DateCreated;System.DateModified;System.FileAttributes;*System.StorageProviderState;*System.OfflineAvailability;*System.OfflineStatus;*System.SharedWith;*System.FileOwner;*System.ComputerName";
const FILE_FULL_DETAILS_SIZE_AFTER_NAME: &str = "prop:System.PropGroup.FileSystem;System.ItemNameDisplay;System.Size;*ExplorerTags.ProjectTag;System.ItemTypeText;System.ItemFolderPathDisplay;System.DateCreated;System.DateModified;System.FileAttributes;*System.StorageProviderState;*System.OfflineAvailability;*System.OfflineStatus;*System.SharedWith;*System.FileOwner;*System.ComputerName";
const FILE_INFO_TIP: &str = "prop:System.ItemTypeText;*ExplorerTags.ProjectTag;System.Size;System.DateModified";

/// Устаревшие статические shell-глаголы прошлых версий (v1.x / ранняя v2.0),
/// указывавшие на %APPDATA%\ExplorerTags\ExplorerTagsUI.exe и вызывавшие
/// ошибку «Приложение не найдено» при переезде в %LOCALAPPDATA%\Programs\ExplorerTags.
const LEGACY_SHELL_VERB_KEYS: &[&str] = &[
    "Software\\Classes\\Directory\\shell\\ExplorerTagsMenu",
    "Software\\Classes\\Directory\\shell\\ExplorerTags\\command",
    "Software\\Classes\\Folder\\shell\\ExplorerTags",
    "Software\\Classes\\Folder\\shell\\ExplorerTagsMenu",
    "Software\\Classes\\*\\shell\\ExplorerTags\\command",
];

fn cleanup_legacy_shell_verbs(root: HKEY) {
    for key in LEGACY_SHELL_VERB_KEYS {
        let _ = reg_delete_tree(root, key);
    }
}

pub fn register_server(hmodule: HMODULE) -> HRESULT {
    let dll_path = match get_module_path(hmodule) {
        Some(p) => p,
        None => return windows::Win32::Foundation::E_FAIL,
    };

    let dll_path_str = dll_path.to_string_lossy().to_string();

    // 1. Регистрируем схему свойств (тихо, без всплывающих окон)
    if let Some(schema_path) = find_schema_path(&dll_path) {
        let schema_wide: Vec<u16> = schema_path
            .to_string_lossy()
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        unsafe {
            PSRegisterPropertySchema(PCWSTR(schema_wide.as_ptr())).ok();
        }
    }

    // 2. Регистрируем COM-классы в HKCU\Software\Classes
    let root = HKEY_CURRENT_USER;
    let _ = reg_set_string(
        root,
        &format!("Software\\Classes\\CLSID\\{MENU_CLSID_STR}"),
        "",
        "ExplorerTags Context Menu",
    );
    let _ = reg_set_string(
        root,
        &format!("Software\\Classes\\CLSID\\{MENU_CLSID_STR}\\InProcServer32"),
        "",
        &dll_path_str,
    );
    let _ = reg_set_string(
        root,
        &format!("Software\\Classes\\CLSID\\{MENU_CLSID_STR}\\InProcServer32"),
        "ThreadingModel",
        "Apartment",
    );

    let _ = reg_set_string(
        root,
        &format!("Software\\Classes\\CLSID\\{PROP_CLSID_STR}"),
        "",
        "ExplorerTags Property Handler",
    );
    let _ = reg_set_string(
        root,
        &format!("Software\\Classes\\CLSID\\{PROP_CLSID_STR}\\InProcServer32"),
        "",
        &dll_path_str,
    );
    let _ = reg_set_string(
        root,
        &format!("Software\\Classes\\CLSID\\{PROP_CLSID_STR}\\InProcServer32"),
        "ThreadingModel",
        "Apartment",
    );

    // 3. Регистрируем пункт контекстного меню
    // Очищаем устаревшие статические ключи от прошлых версий, чтобы не было дубликатов и битых путей
    cleanup_legacy_shell_verbs(root);
    cleanup_legacy_shell_verbs(windows::Win32::System::Registry::HKEY_LOCAL_MACHINE);

    let _ = reg_set_string(
        root,
        "Software\\Classes\\Directory\\shell\\ExplorerTags",
        "ExplorerCommandHandler",
        MENU_CLSID_STR,
    );
    let _ = reg_set_string(
        root,
        "Software\\Classes\\*\\shell\\ExplorerTags",
        "ExplorerCommandHandler",
        MENU_CLSID_STR,
    );

    let icon_val = crate::menu_command::find_menu_icon_spec();
    let _ = reg_set_string(
        root,
        "Software\\Classes\\Directory\\shell\\ExplorerTags",
        "Icon",
        &icon_val,
    );
    let _ = reg_set_string(
        root,
        "Software\\Classes\\*\\shell\\ExplorerTags",
        "Icon",
        &icon_val,
    );

    // 4. Регистрируем Property Handler для каталогов
    let _ = reg_set_string(
        root,
        "Software\\Classes\\Directory\\PropertyHandler",
        "",
        PROP_CLSID_STR,
    );
    let _ = reg_set_string(
        root,
        "Software\\Classes\\Folder\\PropertyHandler",
        "",
        PROP_CLSID_STR,
    );

    // 5. Подключаем свойство ExplorerTags.ProjectTag к панели подробностей папок и файлов
    let size_after_name = read_size_column_after_name_pref();
    let full_details = if size_after_name {
        "prop:System.ItemNameDisplay;System.Size;ExplorerTags.ProjectTag;System.ItemDateModified;System.ItemType"
    } else {
        "prop:System.ItemNameDisplay;ExplorerTags.ProjectTag;System.ItemDateModified;System.ItemType;System.Size"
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
    let _ = reg_set_string(root, "Software\\Classes\\Directory", "FullDetails", full_details);
    let _ = reg_set_string(root, "Software\\Classes\\Directory", "PreviewDetails", full_details);
    let _ = reg_set_string(root, "Software\\Classes\\Folder", "FullDetails", full_details);

    let _ = reg_set_string(root, "Software\\Classes\\*", "PreviewDetails", file_preview);
    let _ = reg_set_string(root, "Software\\Classes\\*", "FullDetails", file_full);
    let _ = reg_set_string(root, "Software\\Classes\\*", "InfoTip", FILE_INFO_TIP);

    // 6. Включаем колонку "Теги" (System.Keywords) и порядок "Размер" сразу после "Имя"
    apply_folder_type_columns(size_after_name);

    S_OK
}

pub fn unregister_server(hmodule: HMODULE) -> HRESULT {
    let dll_path = get_module_path(hmodule);

    // 1. Снимаем регистрацию схемы свойств
    if let Some(dll_p) = &dll_path {
        if let Some(schema_path) = find_schema_path(dll_p) {
            let schema_wide: Vec<u16> = schema_path
                .to_string_lossy()
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            unsafe {
                PSUnregisterPropertySchema(PCWSTR(schema_wide.as_ptr())).ok();
            }
        }
    }

    // 2. Удаляем ключи из HKCU
    let root = HKEY_CURRENT_USER;
    let _ = reg_delete_tree(root, &format!("Software\\Classes\\CLSID\\{MENU_CLSID_STR}"));
    let _ = reg_delete_tree(root, &format!("Software\\Classes\\CLSID\\{PROP_CLSID_STR}"));
    let _ = reg_delete_tree(root, "Software\\Classes\\Directory\\shell\\ExplorerTags");
    let _ = reg_delete_tree(root, "Software\\Classes\\*\\shell\\ExplorerTags");
    cleanup_legacy_shell_verbs(root);
    let _ = reg_delete_tree(root, "Software\\Classes\\Directory\\PropertyHandler");
    let _ = reg_delete_tree(root, "Software\\Classes\\Folder\\PropertyHandler");
    let _ = reg_delete_value(root, "Software\\Classes\\*", "PreviewDetails");
    let _ = reg_delete_value(root, "Software\\Classes\\*", "FullDetails");
    let _ = reg_delete_value(root, "Software\\Classes\\*", "InfoTip");

    remove_folder_type_overrides();

    S_OK
}

fn get_module_path(hmodule: HMODULE) -> Option<PathBuf> {
    unsafe {
        let mut buf = [0u16; 1024];
        let len = GetModuleFileNameW(hmodule, &mut buf);
        if len > 0 {
            Some(PathBuf::from(String::from_utf16_lossy(&buf[..len as usize])))
        } else {
            None
        }
    }
}

fn find_schema_path(dll_path: &std::path::Path) -> Option<PathBuf> {
    let mut current = dll_path.parent();
    while let Some(dir) = current {
        let candidate1 = dir.join("PropertySchema.propdesc");
        if candidate1.is_file() {
            return Some(candidate1);
        }
        let candidate2 = dir.join("res").join("PropertySchema.propdesc");
        if candidate2.is_file() {
            return Some(candidate2);
        }
        current = dir.parent();
    }
    None
}

fn reg_set_string(root: HKEY, subkey: &str, value_name: &str, data: &str) -> Result<()> {
    let subkey_w: Vec<u16> = subkey.encode_utf16().chain(std::iter::once(0)).collect();
    let val_name_w: Vec<u16> = value_name.encode_utf16().chain(std::iter::once(0)).collect();
    let data_w: Vec<u16> = data.encode_utf16().chain(std::iter::once(0)).collect();

    let mut hkey = HKEY::default();
    unsafe {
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
        ).ok()?;

        let bytes = std::slice::from_raw_parts(
            data_w.as_ptr() as *const u8,
            data_w.len() * std::mem::size_of::<u16>(),
        );

        RegSetValueExW(
            hkey,
            if value_name.is_empty() {
                PCWSTR::null()
            } else {
                PCWSTR(val_name_w.as_ptr())
            },
            0,
            REG_SZ,
            Some(bytes),
        ).ok()?;

        let _ = RegCloseKey(hkey);
    }

    Ok(())
}

fn reg_delete_tree(root: HKEY, subkey: &str) -> Result<()> {
    let subkey_w: Vec<u16> = subkey.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let _ = RegDeleteTreeW(root, PCWSTR(subkey_w.as_ptr()));
    }
    Ok(())
}

#[cfg(test)]
pub(crate) fn enable_keywords_column_in_list(col_list: &str) -> String {
    transform_column_list(col_list, true, false)
}

#[cfg(test)]
fn reg_get_string(root: HKEY, subkey: &str, value_name: &str) -> Option<String> {
    let subkey_w: Vec<u16> = subkey.encode_utf16().chain(std::iter::once(0)).collect();
    let val_w: Vec<u16> = value_name.encode_utf16().chain(std::iter::once(0)).collect();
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

fn reg_delete_value(root: HKEY, subkey: &str, value_name: &str) -> Result<()> {
    let subkey_w: Vec<u16> = subkey.encode_utf16().chain(std::iter::once(0)).collect();
    let val_w: Vec<u16> = value_name.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(root, PCWSTR(subkey_w.as_ptr()), 0, KEY_SET_VALUE, &mut hkey).is_ok() {
            let _ = RegDeleteValueW(hkey, PCWSTR(val_w.as_ptr()));
            let _ = RegCloseKey(hkey);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_registry_helpers() {
        let test_key = "Software\\Classes\\ExplorerTagsTestKey";
        let res = reg_set_string(HKEY_CURRENT_USER, test_key, "TestVal", "Hello");
        assert!(res.is_ok());
        let del = reg_delete_tree(HKEY_CURRENT_USER, test_key);
        assert!(del.is_ok());
    }

    #[test]
    fn test_legacy_shell_verbs_include_folder_and_static_command() {
        assert!(LEGACY_SHELL_VERB_KEYS.contains(&"Software\\Classes\\Folder\\shell\\ExplorerTags"));
        assert!(LEGACY_SHELL_VERB_KEYS.contains(&"Software\\Classes\\Folder\\shell\\ExplorerTagsMenu"));
        assert!(LEGACY_SHELL_VERB_KEYS.contains(&"Software\\Classes\\Directory\\shell\\ExplorerTags\\command"));
    }

    #[test]
    fn test_enable_keywords_column_promotes_hidden_keywords_after_visible_columns() {
        let generic = "prop:0(34)System.ItemNameDisplay;0System.DateModified;0System.ItemTypeText;0System.Size;1System.DateCreated;1System.Author;1System.Keywords;1System.Title";
        assert_eq!(
            enable_keywords_column_in_list(generic),
            "prop:0(34)System.ItemNameDisplay;0System.DateModified;0System.ItemTypeText;0System.Size;0System.Keywords;1System.DateCreated;1System.Author;1System.Title"
        );
    }

    #[test]
    fn test_enable_keywords_column_inserts_when_absent() {
        let videos = "prop:0System.ItemNameDisplay;0System.ItemDate;0System.ItemTypeText;0System.Size;0System.Media.Duration;1System.DateCreated";
        assert_eq!(
            enable_keywords_column_in_list(videos),
            "prop:0System.ItemNameDisplay;0System.ItemDate;0System.ItemTypeText;0System.Size;0System.Media.Duration;0System.Keywords;1System.DateCreated"
        );
    }

    #[test]
    fn test_enable_keywords_column_idempotent() {
        let pictures = "prop:0System.ItemNameDisplay;0System.ItemDate;0System.ItemTypeText;0System.Size;0System.Keywords;1System.DateCreated";
        assert_eq!(enable_keywords_column_in_list(pictures), pictures);
    }

    #[test]
    fn test_copy_generic_folder_type_from_hklm_populates_topviews() {
        let test_dst = "Software\\Classes\\ExplorerTagsFolderTypeTest";
        let _ = reg_delete_tree(HKEY_CURRENT_USER, test_dst);
        let src_w: Vec<u16> = "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\FolderTypes\\{5c4f28b5-f869-4e84-8e60-f11db97c5cc7}\0"
            .encode_utf16()
            .collect();
        let dst_w: Vec<u16> = format!("{test_dst}\0").encode_utf16().collect();
        unsafe {
            let mut h_src = HKEY::default();
            RegOpenKeyExW(HKEY_LOCAL_MACHINE, PCWSTR(src_w.as_ptr()), 0, KEY_READ, &mut h_src)
                .ok()
                .expect("open HKLM Generic FolderType");
            let mut h_dst = HKEY::default();
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(dst_w.as_ptr()),
                0,
                PCWSTR::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_ALL_ACCESS,
                None,
                &mut h_dst,
                None,
            )
            .ok()
            .expect("create test dst");
            copy_reg_tree_read_only(h_src, h_dst);
            let _ = RegCloseKey(h_dst);
            let _ = RegCloseKey(h_src);
        }
        let col = reg_get_string(
            HKEY_CURRENT_USER,
            &format!("{test_dst}\\TopViews\\{{00000000-0000-0000-0000-000000000000}}"),
            "ColumnList",
        );
        let _ = reg_delete_tree(HKEY_CURRENT_USER, test_dst);
        assert!(col.is_some(), "TopViews\\{{0000...}}\\ColumnList must be copied from HKLM");
    }
}
