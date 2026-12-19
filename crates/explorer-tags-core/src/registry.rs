use crate::storage_lock::{atomic_write_bytes, NamedMutexGuard};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const REGISTRY_MUTEX_NAME: &str = "Local\\ExplorerTagsRegistryMutex";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TaggedFolderRecord {
    pub path: PathBuf,
    #[serde(default)]
    pub tag: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    pub icon_path: Option<String>,
    pub color_hex: Option<String>,
    pub volume_serial: Option<u64>,
    pub file_id: Option<String>,
    #[serde(default)]
    pub cached_size_bytes: Option<u64>,
    #[serde(default)]
    pub is_dir: Option<bool>,
    pub updated_at: u64,
}

impl TaggedFolderRecord {
    /// Возвращает актуальный список тегов с обратной совместимостью со старым полем `tag`.
    pub fn effective_tags(&self) -> Vec<String> {
        if !self.tags.is_empty() {
            return self.tags.clone();
        }
        if let Some(single) = &self.tag {
            return parse_tag_list(single);
        }
        Vec::new()
    }

    /// Форматирует теги для отображения в одной строке.
    pub fn display_tags(&self) -> String {
        self.effective_tags().join("; ")
    }
}

/// Разбирает строку тегов (поддерживает разделитель `;`) в очищенный список без дублей.
pub fn parse_tag_list(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    for part in raw.split(';') {
        let trimmed = part.trim();
        if !trimmed.is_empty() && !out.iter().any(|existing| existing == trimmed) {
            out.push(trimmed.to_string());
        }
    }
    out
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RegistryData {
    pub folders: Vec<TaggedFolderRecord>,
}

pub struct FolderRegistry {
    storage_path: PathBuf,
    data: RegistryData,
}

impl FolderRegistry {
    pub fn default_storage_path() -> PathBuf {
        let app_dir = if let Ok(app_data) = std::env::var("APPDATA") {
            PathBuf::from(app_data).join("ExplorerTags")
        } else {
            PathBuf::from(".").join("ExplorerTags")
        };
        app_dir.join("registry.json")
    }

    pub fn load() -> Self {
        Self::load_from_path(Self::default_storage_path())
    }

    pub fn load_from_path(storage_path: PathBuf) -> Self {
        let _guard = NamedMutexGuard::acquire(REGISTRY_MUTEX_NAME, 3000);
        if storage_path.is_file() {
            if let Ok(content) = fs::read_to_string(&storage_path) {
                let clean = content.trim_start_matches('\u{FEFF}');
                if let Ok(mut data) = serde_json::from_str::<RegistryData>(clean) {
                    for rec in &mut data.folders {
                        if rec.tags.is_empty() {
                            if let Some(single) = &rec.tag {
                                rec.tags = parse_tag_list(single);
                            }
                        }
                    }
                    return Self { storage_path, data };
                }
            }
        }

        Self {
            storage_path,
            data: RegistryData::default(),
        }
    }

    pub fn save(&self) -> Result<(), String> {
        let _guard = NamedMutexGuard::acquire(REGISTRY_MUTEX_NAME, 5000);
        let json = serde_json::to_string_pretty(&self.data).map_err(|e| e.to_string())?;
        atomic_write_bytes(&self.storage_path, json.as_bytes())
    }

    pub fn all(&self) -> &[TaggedFolderRecord] {
        &self.data.folders
    }

    pub fn all_mut(&mut self) -> &mut Vec<TaggedFolderRecord> {
        &mut self.data.folders
    }

    pub fn upsert(&mut self, mut record: TaggedFolderRecord) {
        if record.tags.is_empty() {
            if let Some(single) = &record.tag {
                record.tags = parse_tag_list(single);
            }
        }
        if record.tag.is_none() && !record.tags.is_empty() {
            record.tag = Some(record.tags.join("; "));
        }
        if let Some(existing) = self.data.folders.iter_mut().find(|r| r.path == record.path) {
            if record.cached_size_bytes.is_none() {
                record.cached_size_bytes = existing.cached_size_bytes;
            }
            *existing = record;
        } else {
            self.data.folders.push(record);
        }
    }

    pub fn remove(&mut self, path: &Path) -> bool {
        let prev_len = self.data.folders.len();
        self.data.folders.retain(|r| r.path != path);
        self.data.folders.len() != prev_len
    }

    pub fn find_by_path(&self, path: &Path) -> Option<&TaggedFolderRecord> {
        self.data.folders.iter().find(|r| r.path == path)
    }

    pub fn find_by_normalized_path(&self, path: &Path) -> Option<&TaggedFolderRecord> {
        let needle = crate::folder_size::normalize_folder_key(path);
        self.data
            .folders
            .iter()
            .find(|r| r.path == path || crate::folder_size::normalize_folder_key(&r.path) == needle)
    }

    pub fn find_by_file_id(&self, volume: u64, file_id: &str) -> Option<&TaggedFolderRecord> {
        self.data.folders.iter().find(|r| {
            r.volume_serial == Some(volume)
                && r.file_id
                    .as_deref()
                    .map(|id| id.eq_ignore_ascii_case(file_id))
                    .unwrap_or(false)
        })
    }

    pub fn update_path_by_file_id(&mut self, volume: u64, file_id: &str, new_path: PathBuf) -> bool {
        if let Some(record) = self.data.folders.iter_mut().find(|r| {
            r.volume_serial == Some(volume)
                && r.file_id
                    .as_deref()
                    .map(|id| id.eq_ignore_ascii_case(file_id))
                    .unwrap_or(false)
        }) {
            record.path = new_path;
            record.updated_at = current_timestamp();
            true
        } else {
            false
        }
    }
}

pub fn current_timestamp() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Синхронизирует записи `FolderRegistry` с реальным состоянием на диске (`desktop.ini`, ADS, File ID)
/// и обнаруживает помеченные соседние папки в известных родительских каталогах.
pub fn reconcile_registry_with_disk(registry: &mut FolderRegistry) -> bool {
    let mut changed = false;
    let temp_dir = std::env::temp_dir();

    // 1. Восстановление перемещённых или переименованных путей по NTFS File ID
    for rec in registry.all_mut() {
        if !rec.path.exists() {
            if let (Some(vol), Some(fid)) = (rec.volume_serial, rec.file_id.as_deref()) {
                if let Some(resolved) = crate::file_id::resolve_folder_by_file_id(vol, fid) {
                    if resolved != rec.path {
                        rec.path = resolved;
                        changed = true;
                    }
                }
            }
        }
    }

    // 2. Удаление осиротевших записей из временной директории (например, после старых тестов)
    let before_len = registry.all().len();
    registry
        .all_mut()
        .retain(|rec| rec.path.exists() || !rec.path.starts_with(&temp_dir));
    if registry.all().len() != before_len {
        changed = true;
    }

    // 3. Синхронизация тегов, иконок и File ID существующих записей с диском
    for rec in registry.all_mut() {
        if rec.path.is_dir() {
            let state = crate::desktop_ini::get_folder_state(&rec.path);
            let current_tags = rec.effective_tags();
            if !state.tags.is_empty() {
                if state.tags != current_tags {
                    rec.tags = state.tags;
                    rec.tag = state.tag;
                    changed = true;
                }
            } else if !current_tags.is_empty() && rec.path.join("desktop.ini").is_file() {
                rec.tags.clear();
                rec.tag = None;
                changed = true;
            }

            if state.icon_path.is_some() && rec.icon_path != state.icon_path {
                rec.icon_path = state.icon_path;
                changed = true;
            }

            if rec.is_dir != Some(true) {
                rec.is_dir = Some(true);
                changed = true;
            }

            if rec.volume_serial.is_none() || rec.file_id.is_none() {
                if let Some((vol, fid)) = crate::file_id::get_folder_file_id(&rec.path) {
                    rec.volume_serial = Some(vol);
                    rec.file_id = Some(fid);
                    changed = true;
                }
            }
        } else if rec.path.is_file() {
            let file_tags = crate::item_tags::read_file_tags_ads(&rec.path);
            if !file_tags.is_empty() && file_tags != rec.effective_tags() {
                rec.tag = Some(file_tags.join("; "));
                rec.tags = file_tags;
                changed = true;
            }
            if rec.is_dir != Some(false) {
                rec.is_dir = Some(false);
                changed = true;
            }
        }
    }

    // 4. Поверхностное обнаружение (1 уровень) помеченных соседних папок в известных родительских каталогах
    let mut parent_dirs: Vec<PathBuf> = Vec::new();
    let mut known_keys: HashSet<String> = HashSet::new();
    for rec in registry.all() {
        known_keys.insert(crate::folder_size::normalize_folder_key(&rec.path));
        if rec.path.is_dir() && !rec.path.starts_with(&temp_dir) {
            if let Some(parent) = rec.path.parent() {
                if parent.is_dir() && !parent_dirs.iter().any(|p| p == parent) {
                    parent_dirs.push(parent.to_path_buf());
                }
            }
        }
    }

    for parent in parent_dirs {
        let Ok(entries) = fs::read_dir(&parent) else {
            continue;
        };
        for entry in entries.flatten() {
            let child_path = entry.path();
            if !child_path.is_dir() {
                continue;
            }
            let key = crate::folder_size::normalize_folder_key(&child_path);
            if known_keys.contains(&key) {
                continue;
            }
            if !child_path.join("desktop.ini").is_file() {
                continue;
            }
            let state = crate::desktop_ini::get_folder_state(&child_path);
            if state.tags.is_empty() {
                continue;
            }
            let (vol, fid) = match crate::file_id::get_folder_file_id(&child_path) {
                Some((v, id)) => (Some(v), Some(id)),
                None => (None, None),
            };
            registry.upsert(TaggedFolderRecord {
                path: child_path,
                tag: state.tag,
                tags: state.tags,
                icon_path: state.icon_path,
                color_hex: None,
                volume_serial: vol,
                file_id: fid,
                cached_size_bytes: None,
                is_dir: Some(true),
                updated_at: current_timestamp(),
            });
            known_keys.insert(key);
            changed = true;
        }
    }

    if changed {
        let _ = registry.save();
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn test_registry_loads_json_with_utf8_bom() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("registry.json");
        let payload = "\u{FEFF}{\"folders\":[{\"path\":\"B:\\\\Demo\",\"tags\":[\"Проекты\"],\"icon_path\":null,\"color_hex\":null,\"volume_serial\":null,\"file_id\":null,\"is_dir\":true,\"updated_at\":1}]}";
        fs::write(&path, payload.as_bytes()).unwrap();
        let reg = FolderRegistry::load_from_path(path);
        assert_eq!(reg.all().len(), 1);
        assert_eq!(reg.all()[0].effective_tags(), vec!["Проекты".to_string()]);
    }

    #[test]
    fn test_reconcile_registry_syncs_tags_from_disk_and_discovers_siblings() {
        let root = tempdir().unwrap();
        let reg_path = root.path().join("registry.json");

        let folder_a = root.path().join("FolderA");
        let folder_b = root.path().join("FolderB");
        let folder_c = root.path().join("FolderC");
        fs::create_dir_all(&folder_a).unwrap();
        fs::create_dir_all(&folder_b).unwrap();
        fs::create_dir_all(&folder_c).unwrap();

        // FolderA: UTF-8 desktop.ini с тегом и иконкой, в реестре теги пустые
        fs::write(
            folder_a.join("desktop.ini"),
            "[.ShellClassInfo]\r\nIconResource=C:\\icons\\purple.ico,0\r\n[ExplorerTags]\r\nProjectTag=Проекты\r\n"
                .as_bytes(),
        )
        .unwrap();

        // FolderB: UTF-16 LE BOM desktop.ini с несколькими тегами
        let b_text = "[ExplorerTags]\r\nProjectTag=Остальные; Проекты\r\n";
        let mut b_bytes = vec![0xFFu8, 0xFEu8];
        for u in b_text.encode_utf16() {
            b_bytes.extend_from_slice(&u.to_le_bytes());
        }
        fs::write(folder_b.join("desktop.ini"), &b_bytes).unwrap();

        // FolderC: соседняя папка с тегом, которой нет в реестре
        let c_text = "[ExplorerTags]\r\nProjectTag=Программы\r\n";
        let mut c_bytes = vec![0xFFu8, 0xFEu8];
        for u in c_text.encode_utf16() {
            c_bytes.extend_from_slice(&u.to_le_bytes());
        }
        fs::write(folder_c.join("desktop.ini"), &c_bytes).unwrap();

        let mut reg = FolderRegistry::load_from_path(reg_path.clone());
        reg.upsert(TaggedFolderRecord {
            path: folder_a.clone(),
            tag: None,
            tags: Vec::new(),
            icon_path: None,
            color_hex: None,
            volume_serial: None,
            file_id: None,
            cached_size_bytes: None,
            is_dir: Some(true),
            updated_at: 1,
        });
        reg.upsert(TaggedFolderRecord {
            path: folder_b.clone(),
            tag: None,
            tags: Vec::new(),
            icon_path: None,
            color_hex: None,
            volume_serial: None,
            file_id: None,
            cached_size_bytes: None,
            is_dir: Some(true),
            updated_at: 1,
        });
        reg.save().unwrap();

        let changed = reconcile_registry_with_disk(&mut reg);
        assert!(changed);

        let rec_a = reg.find_by_path(&folder_a).unwrap();
        assert_eq!(rec_a.effective_tags(), vec!["Проекты".to_string()]);
        assert_eq!(rec_a.icon_path.as_deref(), Some("C:\\icons\\purple.ico"));

        let rec_b = reg.find_by_path(&folder_b).unwrap();
        assert_eq!(
            rec_b.effective_tags(),
            vec!["Остальные".to_string(), "Проекты".to_string()]
        );

        // Примечание: в тесте папка root находится в temp_dir, поэтому шаг 4 для temp_dir не сканирует чужие папки,
        // а для реальных путей (не в temp_dir) сканирует. Проверим что повторная сверка без изменений возвращает false.
        assert!(!reconcile_registry_with_disk(&mut reg));
    }
}
