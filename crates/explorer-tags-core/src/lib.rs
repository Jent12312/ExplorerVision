pub mod desktop_ini;
pub mod file_id;
pub mod folder_columns;
pub mod folder_size;
pub mod folder_size_cache;
pub mod glass_ipc;
pub mod guids;
pub mod icon_tint;
pub mod ipc_broker;
pub mod item_tags;
pub mod pe_symbols;
pub mod registry;
pub mod shell_notify;
pub mod storage_lock;
pub mod tags_store;
pub mod theme;
pub mod updater;
pub mod window_chrome;

pub use desktop_ini::{
    apply_folder_settings, apply_folder_settings_multi, get_folder_state, read_desktop_ini,
    remove_folder_color, remove_folder_tag, reset_folder, write_desktop_ini, FolderState,
    IniDocument,
};
pub use file_id::{get_folder_file_id, resolve_folder_by_file_id};
pub use folder_columns::{
    apply_details_pane_column_order, apply_folder_type_columns, apply_latest_column_preferences,
    copy_reg_tree_read_only, read_size_column_after_name_pref, remove_folder_type_overrides,
    reset_explorer_folder_views_cache, restart_explorer_and_apply_folder_views,
    transform_column_list, write_size_column_after_name_pref, FOLDER_TYPE_GUIDS,
    SIZE_COLUMN_AFTER_NAME_REG_KEY, SIZE_COLUMN_AFTER_NAME_REG_VALUE,
};
pub use folder_size::{
    calculate_folder_size, calculate_folder_size_walk, calculate_folder_size_walk_with_subfolders,
    format_size_human, is_everything_ipc_available, is_network_path, is_system_folder,
    normalize_folder_key, query_everything_folder_size, FolderSizeOptions, FolderSizeResult,
    FolderSizeSource, FolderWalkOutcome, IoLoadProfile,
};
pub use folder_size_cache::{
    extract_local_drive_root, CacheLookup, CachedFolderSizeEntry, FolderSizeCacheStore,
};
pub use guids::*;
pub use icon_tint::{
    get_or_create_styled_tinted_icon, get_or_create_tinted_brand_icon, get_or_create_tinted_icon,
    hsv_to_rgb, render_tinted_preview_rgba, rgb_to_hsv, tint_brand_ico_bytes, tint_ico_bytes,
    CustomIconStyle,
};
pub use glass_ipc::{
    get_uwp_shm_handles, glass_config_path, load_glass_config, publish_fx_snapshot,
    publish_glass_state, publish_uwp_backdrops, publish_uwp_glass_state, read_fx_snapshot,
    read_glass_shm_snapshot, read_uwp_surface_reports, save_glass_config, wait_for_fx_update,
    wait_for_glass_update, GlassLivePayload, GlassShmSnapshot, GlassUwpInitParams,
    GlassUwpSharedConfig, GlassUwpSurfaceReport, FX_EVENT_NAME, FX_SHM_NAME, GLASS_EVENT_NAME,
    GLASS_SHM_NAME, GLASS_UWP_CLIP_APPLIED, GLASS_UWP_CLIP_FAILED, GLASS_UWP_CONFIG_HEADER_BYTES,
    GLASS_UWP_SHM_MAGIC, GLASS_UWP_SHM_NAME, GLASS_UWP_SHM_TOTAL_BYTES, GLASS_UWP_SHM_VERSION,
    GLASS_UWP_TARGET_SEARCH, GLASS_UWP_TARGET_START,
};
pub use ipc_broker::{
    send_broker_request, start_broker_server, BrokerRequest, BrokerResponse, ExplorerFxSnapshot,
    BROKER_PIPE_NAME, BROKER_WORKER_COUNT,
};
pub use item_tags::{
    apply_item_settings, get_item_state, merge_tag_lists, read_file_tags_ads, read_file_tags_fast,
    read_item_tags, remove_item_tags, reset_item, write_file_tags_ads,
};
pub use pe_symbols::{
    ensure_storage_symbols_resolved, extract_pe_rsds, load_cached_storage_offsets,
    system_windows_storage_path, PeDebugInfo, StorageSymbolOffsets,
};
pub use registry::{
    parse_tag_list, reconcile_registry_with_disk, FolderRegistry, TaggedFolderRecord,
};
pub use shell_notify::notify_shell_folder_updated;
pub use storage_lock::{atomic_write_bytes, NamedMutexGuard};
pub use tags_store::{TagItem, TagsConfig, TagsStore};
pub use theme::{
    detect_system_theme, detect_theme_with_accent, read_windows_accent_rgb, AccentPreset,
    SystemTheme,
};
pub use updater::{
    check_for_updates, download_update_installer, is_newer_version, parse_semver, ReleaseInfo,
    UpdateCheckOutcome, APP_VERSION, GITHUB_RELEASES_URL,
};
pub use window_chrome::{
    apply_studio_window_chrome, begin_window_drag, begin_window_resize,
    end_window_drag_resize_session, find_own_visible_window, find_own_window_by_title,
    is_drag_resize_session_active, is_window_maximized, minimize_window,
    start_window_drag_session, start_window_resize_session, toggle_maximize_window,
    update_window_drag_session, update_window_resize_session, ResizeEdge,
};
