use std::path::PathBuf;
use std::sync::RwLock;
use explorer_tags_core::guids::{PKEY_EXPLORER_TAGS_PROJECT_TAG, PKEY_KEYWORDS};
use explorer_tags_core::read_item_tags;
use windows::core::{implement, PCWSTR, Result};
use windows::Win32::Foundation::{E_INVALIDARG, E_POINTER, STG_E_ACCESSDENIED};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Com::StructuredStorage::InitPropVariantFromStringVector;
use windows::Win32::UI::Shell::PropertiesSystem::{
    IInitializeWithFile_Impl, IPropertyStore, IPropertyStore_Impl, PROPERTYKEY,
};
use windows::Win32::UI::Shell::{IInitializeWithItem_Impl, IShellItem, SIGDN_FILESYSPATH};

#[implement(
    IPropertyStore,
    windows::Win32::UI::Shell::IInitializeWithItem,
    windows::Win32::UI::Shell::PropertiesSystem::IInitializeWithFile
)]
pub struct PropertyHandler {
    folder_path: RwLock<PathBuf>,
}

impl PropertyHandler {
    pub fn new() -> Self {
        crate::dll_add_ref();
        Self {
            folder_path: RwLock::new(PathBuf::new()),
        }
    }
}

impl Default for PropertyHandler {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for PropertyHandler {
    fn drop(&mut self) {
        crate::dll_release();
    }
}

impl IInitializeWithItem_Impl for PropertyHandler_Impl {
    fn Initialize(&self, psi: Option<&IShellItem>, _grfmode: u32) -> Result<()> {
        crate::explorer_hooks::ensure_started_if_explorer();
        let Some(item) = psi else {
            return Err(E_INVALIDARG.into());
        };

        unsafe {
            let path_pwstr = item.GetDisplayName(SIGDN_FILESYSPATH)?;
            if let Ok(path_str) = path_pwstr.to_string() {
                if let Ok(mut lock) = self.folder_path.write() {
                    *lock = PathBuf::from(path_str);
                }
            }
            CoTaskMemFree(Some(path_pwstr.0 as _));
        }

        Ok(())
    }
}

impl IInitializeWithFile_Impl for PropertyHandler_Impl {
    fn Initialize(&self, pszfilepath: &PCWSTR, _grfmode: u32) -> Result<()> {
        crate::explorer_hooks::ensure_started_if_explorer();
        if pszfilepath.is_null() {
            return Err(E_INVALIDARG.into());
        }

        unsafe {
            if let Ok(path_str) = pszfilepath.to_string() {
                if let Ok(mut lock) = self.folder_path.write() {
                    *lock = PathBuf::from(path_str);
                }
            }
        }

        Ok(())
    }
}

fn build_string_vector_propvariant(tags: &[String]) -> Result<windows_core::PROPVARIANT> {
    let wides: Vec<Vec<u16>> = tags
        .iter()
        .map(|t| t.encode_utf16().chain(std::iter::once(0)).collect())
        .collect();
    let ptrs: Vec<PCWSTR> = wides.iter().map(|w| PCWSTR(w.as_ptr())).collect();
    unsafe { InitPropVariantFromStringVector(Some(&ptrs)) }
}

#[allow(clippy::not_unsafe_ptr_arg_deref)]
impl IPropertyStore_Impl for PropertyHandler_Impl {
    fn GetCount(&self) -> Result<u32> {
        // Поддерживаем два свойства: Keywords (системные теги) и ExplorerTags.ProjectTag
        Ok(2)
    }

    fn GetAt(&self, iprop: u32, pkey: *mut PROPERTYKEY) -> Result<()> {
        if pkey.is_null() {
            return Err(E_POINTER.into());
        }

        unsafe {
            match iprop {
                0 => *pkey = PKEY_KEYWORDS,
                1 => *pkey = PKEY_EXPLORER_TAGS_PROJECT_TAG,
                _ => return Err(E_INVALIDARG.into()),
            }
        }
        Ok(())
    }

    fn GetValue(&self, key: *const PROPERTYKEY) -> Result<windows_core::PROPVARIANT> {
        if key.is_null() {
            return Err(E_POINTER.into());
        }

        let k = unsafe { &*key };
        let is_custom_tag = k.fmtid == PKEY_EXPLORER_TAGS_PROJECT_TAG.fmtid
            && k.pid == PKEY_EXPLORER_TAGS_PROJECT_TAG.pid;
        let is_keywords = k.fmtid == PKEY_KEYWORDS.fmtid && k.pid == PKEY_KEYWORDS.pid;

        if !is_custom_tag && !is_keywords {
            return Ok(windows_core::PROPVARIANT::default());
        }

        let item_path = {
            let lock = self.folder_path.read().unwrap();
            lock.clone()
        };

        let tags = read_item_tags(&item_path);
        if !tags.is_empty() {
            return build_string_vector_propvariant(&tags);
        }

        Ok(windows_core::PROPVARIANT::default())
    }

    fn SetValue(
        &self,
        _key: *const PROPERTYKEY,
        _propvar: *const windows_core::PROPVARIANT,
    ) -> Result<()> {
        Err(STG_E_ACCESSDENIED.into())
    }

    fn Commit(&self) -> Result<()> {
        Err(STG_E_ACCESSDENIED.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use explorer_tags_core::parse_tag_list;

    #[test]
    fn test_build_multi_tag_vector_propvariant() {
        let tags = parse_tag_list("Важно; Срочно; Важно");
        assert_eq!(tags, vec!["Важно".to_string(), "Срочно".to_string()]);
        let pv = build_string_vector_propvariant(&tags).expect("propvariant vector created");
        let debug_repr = format!("{pv:?}");
        assert!(!debug_repr.is_empty());
    }
}
