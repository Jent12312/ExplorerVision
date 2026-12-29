#![windows_subsystem = "windows"]

slint::include_modules!();

mod autostart;
mod explorer_fx;
mod folder_size_service;
mod glass_ui;
mod hook_injector;
mod quick_look;
mod tray;

use autostart::{is_autostart_enabled, set_autostart_enabled};
use explorer_fx::ExplorerFxConfig;
use explorer_glass_core::{ExplorerBackdropMode, GlassConfig};
use explorer_glass_dwm::{
    detect_os_build, load_cached_probe, read_dwmapi_fingerprint, run_in_process_probe,
    run_or_load_cached_probe,
};
use explorer_tags_core::{
    apply_latest_column_preferences, apply_studio_window_chrome, check_for_updates,
    detect_theme_with_accent, download_update_installer, end_window_drag_resize_session,
    find_own_window_by_title, format_size_human, is_drag_resize_session_active,
    is_everything_ipc_available, load_glass_config, minimize_window, publish_fx_snapshot,
    publish_glass_state, read_item_tags, reconcile_registry_with_disk, reset_item,
    restart_explorer_and_apply_folder_views, save_glass_config, start_broker_server,
    start_window_drag_session, start_window_resize_session, toggle_maximize_window,
    update_window_drag_session, update_window_resize_session, write_size_column_after_name_pref,
    AccentPreset, BrokerRequest, BrokerResponse, FolderRegistry, FolderSizeOptions,
    GlassLivePayload, IoLoadProfile, ReleaseInfo, ResizeEdge, TagsStore, UpdateCheckOutcome,
    APP_VERSION, GITHUB_RELEASES_URL,
};
use folder_size_service::FolderSizeService;
use quick_look::keyboard_hook::{
    get_last_explorer_hwnd, is_our_quicklook_window, is_quicklook_enabled, is_quicklook_open,
    set_last_explorer_hwnd, set_on_close, set_on_glass_kill_hotkey, set_on_trigger,
    set_quicklook_enabled, set_quicklook_hwnd_for_kbd, set_quicklook_open, start_keyboard_hook,
    stop_keyboard_hook, trigger_quicklook_close_from_window,
};
use quick_look::mouse_hook::{
    dispatch_mouse_wheel, set_on_mouse_close, set_on_mouse_wheel, set_quicklook_hwnd_for_mouse,
    start_mouse_hook, stop_mouse_hook,
};
use quick_look::office_export;
use quick_look::preview_host::PreviewHostController;
use quick_look::webview_host::{WebViewContent, WebViewHostController};
use quick_look::worker::{current_preview_gen, next_preview_gen, PreviewWorker};
use quick_look::{FilePreviewData, PaginationKind, RawImageData, ViewMode};
use slint::{ComponentHandle, Model, ModelRc, SharedPixelBuffer, VecModel};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tray::{set_tray_action_callback, show_tray_balloon, wake_existing_tray, TrayIcon};
use windows::core::{w, HSTRING};
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE, HWND, LPARAM, LRESULT, RECT, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromWindow, RedrawWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    RDW_ALLCHILDREN, RDW_INVALIDATE, RDW_UPDATENOW,
};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    CallWindowProcW, FindWindowW, GetForegroundWindow, GetSystemMetrics, GetWindowLongPtrW,
    GetWindowRect, SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, GWL_EXSTYLE,
    GWLP_WNDPROC, HWND_TOPMOST, SM_CXSCREEN, SM_CYSCREEN, SWP_FRAMECHANGED, SWP_NOACTIVATE,
    SWP_NOSIZE, SWP_NOZORDER, SW_SHOWNORMAL, WNDPROC, WS_EX_NOACTIVATE,
};

struct SingleInstanceGuard(HANDLE);

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        if !self.0 .0.is_null() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

fn acquire_single_instance() -> Option<SingleInstanceGuard> {
    let handle = unsafe { CreateMutexW(None, false, w!("Local\\ExplorerTagsTraySingleInstance")) };
    match handle {
        Ok(h) if !h.0.is_null() => {
            let err = unsafe { GetLastError() };
            if err == ERROR_ALREADY_EXISTS {
                unsafe {
                    let _ = CloseHandle(h);
                }
                None
            } else {
                Some(SingleInstanceGuard(h))
            }
        }
        _ => None,
    }
}

fn log_app(msg: &str) {
    if let Ok(app_data) = std::env::var("APPDATA") {
        let p = PathBuf::from(app_data).join("ExplorerTags").join("tray_debug.log");
        let _ = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(p)
            .map(|mut f| {
                use std::io::Write;
                writeln!(f, "[{}] {}", chrono_or_simple(), msg).ok();
            });
    }
}

fn chrono_or_simple() -> String {
    format!("{:?}", std::time::SystemTime::now())
}

static GLASS_LIVE_STATE: std::sync::OnceLock<Mutex<GlassLivePayload>> =
    std::sync::OnceLock::new();

fn glass_state_lock() -> &'static Mutex<GlassLivePayload> {
    GLASS_LIVE_STATE.get_or_init(|| {
        let mut payload = GlassLivePayload::default();
        payload.config = load_glass_config();
        let os = detect_os_build();
        if let Ok(fp) = read_dwmapi_fingerprint() {
            if let Some(cached) = load_cached_probe(&TagsStore::app_data_dir(), &os, &fp) {
                payload.capability = cached.backend;
            }
        }
        Mutex::new(payload)
    })
}

fn current_glass_payload() -> GlassLivePayload {
    glass_state_lock()
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default()
}

fn publish_glass_and_notify_targets(payload: &GlassLivePayload) {
    let _ = publish_glass_state(payload);
    let glass_active =
        !payload.kill_switch && payload.config.mode == ExplorerBackdropMode::Glass;
    hook_injector::notify_glass_targets_changed(
        glass_active,
        payload.config.shell_surfaces.start_menu,
        payload.config.shell_surfaces.search,
    );
}

fn handle_cli_args() -> Option<Result<(), Box<dyn std::error::Error>>> {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--probe-dwm") {
        let report = run_in_process_probe();
        if let Ok(json) = serde_json::to_string_pretty(&report) {
            println!("{json}");
        }
        return Some(Ok(()));
    }
    if args.iter().any(|a| a == "--glass-on") {
        let mut cfg = load_glass_config();
        cfg.mode = ExplorerBackdropMode::Glass;
        let _ = save_glass_config(&cfg);
        let mut payload = current_glass_payload();
        payload.kill_switch = false;
        payload.config = cfg;
        let _ = publish_glass_state(&payload);
        std::thread::sleep(std::time::Duration::from_millis(300));
        return Some(Ok(()));
    }
    if args.iter().any(|a| a == "--glass-off") {
        let mut cfg = load_glass_config();
        cfg.mode = ExplorerBackdropMode::Off;
        let _ = save_glass_config(&cfg);
        let mut payload = current_glass_payload();
        payload.kill_switch = false;
        payload.config = cfg;
        let _ = publish_glass_state(&payload);
        std::thread::sleep(std::time::Duration::from_millis(300));
        return Some(Ok(()));
    }
    if args.iter().any(|a| a == "--glass-kill") {
        let mut payload = current_glass_payload();
        payload.kill_switch = true;
        let _ = publish_glass_state(&payload);
        std::thread::sleep(std::time::Duration::from_millis(300));
        return Some(Ok(()));
    }
    if args.iter().any(|a| a == "--glass-diag") {
        let mut payload = explorer_tags_core::read_glass_shm_snapshot()
            .map(|s| s.payload)
            .unwrap_or_else(current_glass_payload);
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(1);
        payload.diag_seq = payload.diag_seq.saturating_add(1).max(ts);
        let _ = publish_glass_state(&payload);
        std::thread::sleep(std::time::Duration::from_millis(2600));
        let log_path = TagsStore::app_data_dir().join("glass_diag.log");
        println!("DIAG_LOG: {}", log_path.display());
        if let Ok(text) = std::fs::read_to_string(&log_path) {
            println!("{text}");
        } else {
            println!("(glass_diag.log not created yet)");
        }
        return Some(Ok(()));
    }
    None
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    if let Some(res) = handle_cli_args() {
        return res;
    }

    let _instance_guard = match acquire_single_instance() {
        Some(g) => g,
        None => {
            let _ = wake_existing_tray();
            return Ok(());
        }
    };

    std::panic::set_hook(Box::new(|info| {
        log_app(&format!("PANIC: {}", info));
    }));

    log_app("--- Starting explorer-tags-tray ---");
    std::env::set_var("SLINT_BACKEND", "winit-software");

    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }

    let settings_win = match SettingsWindow::new() {
        Ok(w) => {
            log_app("SettingsWindow created successfully");
            w
        }
        Err(e) => {
            log_app(&format!("Failed to create SettingsWindow: {:?}", e));
            return Err(Box::new(e));
        }
    };
    let quicklook_win = match QuickLookWindow::new() {
        Ok(w) => {
            log_app("QuickLookWindow created successfully");
            w
        }
        Err(e) => {
            log_app(&format!("Failed to create QuickLookWindow: {:?}", e));
            return Err(Box::new(e));
        }
    };
    if let Some(hwnd) = get_quicklook_hwnd() {
        ensure_quicklook_noactivate(hwnd);
        set_quicklook_hwnd_for_mouse(hwnd);
        set_quicklook_hwnd_for_kbd(hwnd);
    }

    let tray_icon_file = find_tray_icon_file();
    let _tray_icon = match TrayIcon::new(tray_icon_file.as_ref()) {
        Ok(t) => {
            log_app("TrayIcon created successfully");
            Some(t)
        }
        Err(e) => {
            log_app(&format!("TrayIcon creation warning: {}", e));
            None
        }
    };

    // Реестр папок (+ автоматическое восстановление переименованных/перемещённых через NTFS File ID)
    let mut initial_reg = FolderRegistry::load();
    reconcile_registry_paths(&mut initial_reg);
    let registry_rc = Arc::new(Mutex::new(initial_reg));
    let tags_store_rc = Arc::new(Mutex::new(TagsStore::load()));

    // Конфиг Вида Проводника, сервис размеров папок и Named Pipe брокер
    let initial_fx = explorer_fx::get_config();
    let _ = publish_fx_snapshot(&initial_fx.to_snapshot());
    let size_service = FolderSizeService::new(FolderSizeOptions {
        skip_system: initial_fx.skip_system_folders,
        skip_network: initial_fx.skip_network_drives,
        time_budget_ms: 0,
        io_load: initial_fx.io_load,
    });

    {
        let broker_sizes = Arc::clone(&size_service);
        start_broker_server(move |req| match req {
            BrokerRequest::Ping => BrokerResponse::Pong,
            BrokerRequest::GetFolderSize { path, allow_walk } => {
                let cfg = explorer_fx::get_config();
                if !cfg.folder_size_enabled || !cfg.folder_sizes_in_system_column {
                    return BrokerResponse::FolderSize {
                        found: false,
                        pending: false,
                        result: None,
                    };
                }
                let (res, pending) = broker_sizes.query_for_broker(Path::new(&path), allow_walk);
                BrokerResponse::FolderSize {
                    found: res.is_some(),
                    pending,
                    result: res,
                }
            }
            BrokerRequest::GetItemTags { path } => BrokerResponse::ItemTags {
                tags: read_item_tags(Path::new(&path)),
            },
            BrokerRequest::GetFxConfig => BrokerResponse::FxConfig {
                config: explorer_fx::get_config().to_snapshot(),
            },
            BrokerRequest::GetGlassState => BrokerResponse::GlassState {
                payload: current_glass_payload(),
            },
        });
    }

    {
        let initial_glass = current_glass_payload();
        publish_glass_and_notify_targets(&initial_glass);
        let probe_ui_weak = settings_win.as_weak();
        std::thread::spawn(move || {
            if let Ok(exe) = std::env::current_exe() {
                let report = run_or_load_cached_probe(&exe, &TagsStore::app_data_dir());
                let updated_payload = if let Ok(mut guard) = glass_state_lock().lock() {
                    guard.capability = report.backend;
                    guard.config = load_glass_config();
                    publish_glass_and_notify_targets(&guard);
                    Some(guard.clone())
                } else {
                    None
                };
                if let Some(payload) = updated_payload {
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = probe_ui_weak.upgrade() {
                            sync_glass_to_settings_ui(&ui, &payload);
                        }
                    });
                }
            }
        });
    }

    explorer_fx::start_explorer_fx_controller();

    {
        let set_weak_hooks = settings_win.as_weak();
        hook_injector::start_native_hooks_watcher(move || {
            let weak_inner = set_weak_hooks.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = weak_inner.upgrade() {
                    let st = hook_injector::get_native_hooks_status();
                    ui.set_native_hooks_status_text(st.status_text.into());
                }
            });
        });
    }

    apply_theme_to_windows(
        &settings_win,
        &quicklook_win,
        &initial_fx.theme_mode,
        &initial_fx.accent_preset,
    );
    refresh_folders_in_settings(&settings_win, &registry_rc.lock().unwrap(), "", "", 0);
    refresh_tags_in_settings(
        &settings_win,
        &tags_store_rc.lock().unwrap(),
        &registry_rc.lock().unwrap(),
    );
    settings_win.set_autostart_enabled(is_autostart_enabled());
    settings_win.set_quicklook_enabled(is_quicklook_enabled());
    settings_win.set_app_version_text(format!("v{APP_VERSION}").into());
    sync_fx_to_settings_ui(&settings_win, &initial_fx);
    sync_glass_to_settings_ui(&settings_win, &current_glass_payload());

    // QuickLook состояние текущего файла, хост нативного Office-превью, WebView2-хост и фоновый воркер
    office_export::prune_preview_cache_async();
    let current_viewed_path = Arc::new(Mutex::new(None::<PathBuf>));
    let last_applied_path = Arc::new(Mutex::new(None::<String>));
    let last_non_code_mode = Arc::new(Mutex::new(ViewMode::Image));
    let page_state = Arc::new(Mutex::new((PaginationKind::None, 0u32, 0u32)));
    let webview_pair_state = Arc::new(Mutex::new((None::<WebViewContent>, None::<WebViewContent>)));
    let prev_foreground_hwnd = Arc::new(Mutex::new(0isize));
    let smooth_scroll_remaining = Arc::new(Mutex::new(0.0f32));
    let preview_host = PreviewHostController::start();
    let webview_host = WebViewHostController::start();

    let ql_weak = quicklook_win.as_weak();
    let ql_weak_for_close = quicklook_win.as_weak();
    let host_for_close = preview_host.clone();
    let wv_for_close = webview_host.clone();
    let last_path_for_close = Arc::clone(&last_applied_path);
    let smooth_for_close = Arc::clone(&smooth_scroll_remaining);

    quicklook_win.on_close_clicked(move || {
        next_preview_gen();
        set_quicklook_open(false);
        *last_path_for_close.lock().unwrap() = None;
        reset_smooth_scroll(&smooth_for_close);
        host_for_close.hide();
        wv_for_close.hide();
        if let Some(hwnd) = get_quicklook_hwnd() {
            ensure_quicklook_noactivate(hwnd);
        }
        if let Some(ql) = ql_weak_for_close.upgrade() {
            clear_quicklook_ui_state(&ql);
            ql.hide().ok();
        }
        restore_explorer_focus_if_needed();
    });

    let curr_path_for_open = Arc::clone(&current_viewed_path);
    let ql_weak_for_open = quicklook_win.as_weak();
    let host_for_open = preview_host.clone();
    let wv_for_open = webview_host.clone();
    let last_path_for_open = Arc::clone(&last_applied_path);
    let smooth_for_open = Arc::clone(&smooth_scroll_remaining);
    quicklook_win.on_open_with_clicked(move || {
        next_preview_gen();
        if let Ok(lock) = curr_path_for_open.lock() {
            if let Some(p) = lock.as_ref() {
                let p_str = p.to_string_lossy().to_string();
                let p_hstring = HSTRING::from(p_str.as_str());
                // SAFETY: ShellExecuteW с валидным HSTRING пути.
                unsafe {
                    let _ = ShellExecuteW(
                        None,
                        w!("open"),
                        &p_hstring,
                        None,
                        None,
                        SW_SHOWNORMAL,
                    );
                }
            }
        }
        set_quicklook_open(false);
        *last_path_for_open.lock().unwrap() = None;
        reset_smooth_scroll(&smooth_for_open);
        host_for_open.hide();
        wv_for_open.hide();
        if let Some(hwnd) = get_quicklook_hwnd() {
            ensure_quicklook_noactivate(hwnd);
        }
        if let Some(ql) = ql_weak_for_open.upgrade() {
            clear_quicklook_ui_state(&ql);
            ql.hide().ok();
        }
    });

    let last_mode_for_toggle = Arc::clone(&last_non_code_mode);
    let ql_weak_for_toggle = quicklook_win.as_weak();
    let smooth_for_toggle = Arc::clone(&smooth_scroll_remaining);
    let wv_for_toggle = webview_host.clone();
    let wv_pair_for_toggle = Arc::clone(&webview_pair_state);
    let curr_path_for_toggle = Arc::clone(&current_viewed_path);
    quicklook_win.on_toggle_code_view(move |show_code| {
        reset_smooth_scroll(&smooth_for_toggle);
        let Some(ql) = ql_weak_for_toggle.upgrade() else {
            return;
        };
        let (main_wv, alt_wv) = {
            let guard = wv_pair_for_toggle.lock().unwrap();
            (guard.0.clone(), guard.1.clone())
        };
        if let (Some(main_c), Some(alt_c)) = (main_wv, alt_wv) {
            if let Some(hwnd) = get_quicklook_hwnd() {
                let target = if show_code { alt_c } else { main_c };
                let path = curr_path_for_toggle
                    .lock()
                    .unwrap()
                    .clone()
                    .unwrap_or_default();
                let vp_rect = viewport_screen_rect(hwnd);
                wv_for_toggle.show(
                    current_preview_gen(),
                    hwnd,
                    path,
                    vp_rect,
                    target,
                    Box::new(|_, _| {}),
                );
                return;
            }
        }

        if show_code {
            ql.set_view_mode(ViewMode::Code as i32);
        } else {
            let restored = *last_mode_for_toggle.lock().unwrap();
            ql.set_view_mode(restored as i32);
        }
        ql.invoke_reset_scroll();
    });

    let ql_weak_on_close = quicklook_win.as_weak();
    let host_for_kbd_close = preview_host.clone();
    let wv_for_kbd_close = webview_host.clone();
    let last_path_kbd_close = Arc::clone(&last_applied_path);
    let smooth_kbd_close = Arc::clone(&smooth_scroll_remaining);
    set_on_close(move || {
        next_preview_gen();
        *last_path_kbd_close.lock().unwrap() = None;
        host_for_kbd_close.hide();
        wv_for_kbd_close.hide();
        let ql_weak_inner = ql_weak_on_close.clone();
        let smooth_inner = Arc::clone(&smooth_kbd_close);
        let _ = slint::invoke_from_event_loop(move || {
            reset_smooth_scroll(&smooth_inner);
            if let Some(hwnd) = get_quicklook_hwnd() {
                ensure_quicklook_noactivate(hwnd);
            }
            if let Some(ql) = ql_weak_inner.upgrade() {
                clear_quicklook_ui_state(&ql);
                ql.hide().ok();
            }
            restore_explorer_focus_if_needed();
        });
    });

    // Фоновый STA-воркер загрузки превью (P1) + коллбэк применения в UI
    let worker_slot: Arc<Mutex<Option<PreviewWorker>>> = Arc::new(Mutex::new(None));
    let worker_slot_for_cb = Arc::clone(&worker_slot);
    let ql_weak_worker = ql_weak.clone();
    let host_for_worker = preview_host.clone();
    let wv_for_worker = webview_host.clone();
    let last_mode_worker = Arc::clone(&last_non_code_mode);
    let page_state_worker = Arc::clone(&page_state);
    let wv_pair_worker = Arc::clone(&webview_pair_state);
    let prev_fg_worker = Arc::clone(&prev_foreground_hwnd);
    let last_path_worker = Arc::clone(&last_applied_path);
    let smooth_worker = Arc::clone(&smooth_scroll_remaining);

    let preview_worker = PreviewWorker::start(Arc::clone(&size_service), move |gen, preview| {
        let ql_weak_inner = ql_weak_worker.clone();
        let host_inner = host_for_worker.clone();
        let wv_inner = wv_for_worker.clone();
        let worker_slot_inner = Arc::clone(&worker_slot_for_cb);
        let last_mode_inner = Arc::clone(&last_mode_worker);
        let page_state_inner = Arc::clone(&page_state_worker);
        let wv_pair_inner = Arc::clone(&wv_pair_worker);
        let prev_fg_inner = Arc::clone(&prev_fg_worker);
        let last_path_inner = Arc::clone(&last_path_worker);
        let smooth_inner = Arc::clone(&smooth_worker);

        let _ = slint::invoke_from_event_loop(move || {
            if gen != current_preview_gen() || !quick_look::keyboard_hook::is_quicklook_open() {
                return;
            }
            let Some(ql) = ql_weak_inner.upgrade() else {
                return;
            };

            let fx = explorer_fx::get_config();
            apply_theme_to_quicklook(&ql, &fx.theme_mode, &fx.accent_preset);

            if preview.view_mode != ViewMode::Code {
                *last_mode_inner.lock().unwrap() = preview.view_mode;
            }
            *page_state_inner.lock().unwrap() = (
                preview.pagination_kind,
                preview.page_index,
                preview.page_count,
            );
            *wv_pair_inner.lock().unwrap() = (
                preview.webview_content.clone(),
                preview.alt_code_webview.clone(),
            );

            let is_same_file_page_flip = preview.pagination_kind != PaginationKind::None
                && last_path_inner.lock().unwrap().as_deref() == Some(preview.file_path.as_str());

            if is_same_file_page_flip {
                // Перелистывание страницы того же документа/таблицы/кода: обновляем содержимое на месте,
                // не трогая окно, позицию и фокус Проводника!
                if let Some(img_raw) = preview.image {
                    ql.set_image_preview(raw_to_slint_image(img_raw));
                }
                ql.set_image_width(preview.image_width as i32);
                ql.set_image_height(preview.image_height as i32);
                ql.set_page_index(preview.page_index as i32);
                ql.set_page_count(preview.page_count as i32);
                ql.set_metadata_badge(preview.metadata_badge.into());
                if !preview.code_lines.is_empty() {
                    ql.set_code_lines(to_slint_code_lines(preview.code_lines));
                    ql.set_code_stats(preview.code_stats.into());
                }
                ql.set_show_source_code(false);
                if let Some(wv_content) = preview.webview_content {
                    if let Some(hwnd) = get_quicklook_hwnd() {
                        let vp_rect = viewport_screen_rect(hwnd);
                        wv_inner.show(
                            gen,
                            hwnd,
                            PathBuf::from(&preview.file_path),
                            vp_rect,
                            wv_content,
                            Box::new(|_, _| {}),
                        );
                    }
                } else {
                    ql.invoke_reset_scroll();
                }
                ql.window().request_redraw();
                return;
            }

            *last_path_inner.lock().unwrap() = Some(preview.file_path.clone());
            reset_smooth_scroll(&smooth_inner);

            let prev_fg_val = *prev_fg_inner.lock().unwrap();
            let prev_fg = HWND(prev_fg_val as *mut _);
            let ref_hwnd = if !prev_fg.0.is_null() {
                prev_fg
            } else {
                // SAFETY: GetForegroundWindow безопасен.
                unsafe { GetForegroundWindow() }
            };
            let work_rect = get_work_area_for_window(ref_hwnd);

            let file_path_buf = PathBuf::from(&preview.file_path);
            let use_native_host = preview.use_native_host;
            let webview_content = preview.webview_content.clone();
            let view_mode = preview.view_mode;
            let img_w = preview.image_width;
            let img_h = preview.image_height;

            apply_preview_to_ui(&ql, preview);

            // Гарантируем WS_EX_NOACTIVATE до первого показа окна
            if let Some(hwnd) = get_quicklook_hwnd() {
                ensure_quicklook_noactivate(hwnd);
                set_quicklook_hwnd_for_mouse(hwnd);
                set_quicklook_hwnd_for_kbd(hwnd);
            }

            ql.show().ok();

            let (target_w, target_h) = match view_mode {
                ViewMode::Image | ViewMode::Pdf if img_w > 0 && img_h > 0 => {
                    calculate_adaptive_window_size(img_w, img_h, work_rect)
                }
                ViewMode::Code | ViewMode::Document => (840, 590),
                ViewMode::NativeHost | ViewMode::WebView => (900, 650),
                ViewMode::Generic | ViewMode::Media => (640, 440),
                _ => (780, 530),
            };

            if let Some(hwnd) = get_quicklook_hwnd() {
                ensure_quicklook_noactivate(hwnd);
                install_quicklook_wheel_subclass(hwnd);
                set_quicklook_hwnd_for_mouse(hwnd);
                set_quicklook_hwnd_for_kbd(hwnd);

                let is_dark = detect_theme_with_accent(&fx.theme_mode, &fx.accent_preset).is_dark;
                apply_window_styling_and_position(hwnd, target_w, target_h, work_rect, is_dark);

                // Страховка на самом первом показе: возвращаем фокус Проводнику, если winit перехватил его
                // SAFETY: GetForegroundWindow и SetForegroundWindow безопасны для валидных HWND.
                unsafe {
                    if GetForegroundWindow() == hwnd && !prev_fg.0.is_null() && prev_fg != hwnd {
                        let _ = SetForegroundWindow(prev_fg);
                    }
                }

                // После безопасного неактивного показа снимаем WS_EX_NOACTIVATE,
                // чтобы тачпад Synaptics (SynTPEnh) и клики мышью видели окно QuickLook.
                clear_quicklook_noactivate(hwnd);

                if use_native_host {
                    wv_inner.hide();
                    let vp_rect = viewport_screen_rect(hwnd);
                    let w_slot = Arc::clone(&worker_slot_inner);
                    host_inner.show(
                        gen,
                        hwnd,
                        file_path_buf,
                        vp_rect,
                        Box::new(move |failed_gen, failed_path| {
                            if let Some(w) = w_slot.lock().unwrap().as_ref() {
                                w.request_office_fallback(failed_gen, failed_path);
                            }
                        }),
                    );
                } else if let Some(wv_c) = webview_content {
                    host_inner.hide();
                    let vp_rect = viewport_screen_rect(hwnd);
                    let w_slot = Arc::clone(&worker_slot_inner);
                    let ql_weak_wv_fail = ql_weak_inner.clone();
                    wv_inner.show(
                        gen,
                        hwnd,
                        file_path_buf,
                        vp_rect,
                        wv_c,
                        Box::new(move |failed_gen, failed_path| {
                            let ql_w = ql_weak_wv_fail.clone();
                            let ws = Arc::clone(&w_slot);
                            let _ = slint::invoke_from_event_loop(move || {
                                if failed_gen != current_preview_gen() {
                                    return;
                                }
                                if let Some(ql_win) = ql_w.upgrade() {
                                    if ql_win.get_code_lines().row_count() > 0 {
                                        ql_win.set_view_mode(ViewMode::Code as i32);
                                        ql_win.window().request_redraw();
                                        return;
                                    }
                                    if ql_win.get_doc_blocks().row_count() > 0 {
                                        ql_win.set_view_mode(ViewMode::Document as i32);
                                        ql_win.window().request_redraw();
                                        return;
                                    }
                                }
                                if let Some(w) = ws.lock().unwrap().as_ref() {
                                    w.request_file(failed_gen, failed_path);
                                }
                            });
                        }),
                    );
                } else {
                    host_inner.hide();
                    wv_inner.hide();
                }
            }
        });
    });
    *worker_slot.lock().unwrap() = Some(preview_worker.clone());

    let last_page_flip = Arc::new(Mutex::new(std::time::Instant::now() - std::time::Duration::from_secs(1)));

    let curr_path_prev_page = Arc::clone(&current_viewed_path);
    let page_state_prev = Arc::clone(&page_state);
    let worker_prev_page = preview_worker.clone();
    let flip_prev_guard = Arc::clone(&last_page_flip);
    let ql_weak_prev_page = quicklook_win.as_weak();
    quicklook_win.on_prev_page(move || {
        {
            let mut last = flip_prev_guard.lock().unwrap();
            if last.elapsed() < std::time::Duration::from_millis(160) {
                return;
            }
            *last = std::time::Instant::now();
        }
        let target = {
            let mut st = page_state_prev.lock().unwrap();
            if st.2 > 1 && st.1 > 0 {
                st.1 -= 1;
                Some((st.0, st.1))
            } else {
                None
            }
        };
        if let Some((kind, new_idx)) = target {
            if let Some(ql) = ql_weak_prev_page.upgrade() {
                ql.set_page_index(new_idx as i32);
            }
            if let Some(path) = curr_path_prev_page.lock().unwrap().clone() {
                let gen = next_preview_gen();
                match kind {
                    PaginationKind::PdfWinRt => worker_prev_page.request_pdf_page(gen, path, new_idx),
                    PaginationKind::Code => worker_prev_page.request_text_page(gen, path, new_idx),
                    PaginationKind::Csv => worker_prev_page.request_csv_page(gen, path, new_idx),
                    PaginationKind::Xlsx => worker_prev_page.request_xlsx_page(gen, path, new_idx),
                    PaginationKind::None => {}
                }
            }
        }
    });

    let curr_path_next_page = Arc::clone(&current_viewed_path);
    let page_state_next = Arc::clone(&page_state);
    let worker_next_page = preview_worker.clone();
    let flip_next_guard = Arc::clone(&last_page_flip);
    let ql_weak_next_page = quicklook_win.as_weak();
    quicklook_win.on_next_page(move || {
        {
            let mut last = flip_next_guard.lock().unwrap();
            if last.elapsed() < std::time::Duration::from_millis(160) {
                return;
            }
            *last = std::time::Instant::now();
        }
        let target = {
            let mut st = page_state_next.lock().unwrap();
            if st.2 > 1 && st.1 + 1 < st.2 {
                st.1 += 1;
                Some((st.0, st.1))
            } else {
                None
            }
        };
        if let Some((kind, new_idx)) = target {
            if let Some(ql) = ql_weak_next_page.upgrade() {
                ql.set_page_index(new_idx as i32);
            }
            if let Some(path) = curr_path_next_page.lock().unwrap().clone() {
                let gen = next_preview_gen();
                match kind {
                    PaginationKind::PdfWinRt => worker_next_page.request_pdf_page(gen, path, new_idx),
                    PaginationKind::Code => worker_next_page.request_text_page(gen, path, new_idx),
                    PaginationKind::Csv => worker_next_page.request_csv_page(gen, path, new_idx),
                    PaginationKind::Xlsx => worker_next_page.request_xlsx_page(gen, path, new_idx),
                    PaginationKind::None => {}
                }
            }
        }
    });

    let curr_path_for_trigger = Arc::clone(&current_viewed_path);
    let prev_fg_trigger = Arc::clone(&prev_foreground_hwnd);
    let host_for_trigger = preview_host.clone();
    let wv_for_trigger = webview_host.clone();
    let worker_for_trigger = preview_worker.clone();
    set_on_trigger(move |path| {
        let gen = next_preview_gen();
        // SAFETY: Запоминаем активное окно Проводника до показа QuickLook.
        let fg = unsafe { GetForegroundWindow() };
        let ql_hwnd_opt = get_quicklook_hwnd();
        if !fg.0.is_null() && ql_hwnd_opt != Some(fg) && !is_our_quicklook_window(fg) {
            *prev_fg_trigger.lock().unwrap() = fg.0 as isize;
            set_last_explorer_hwnd(fg);
        }

        if let Ok(mut lock) = curr_path_for_trigger.lock() {
            *lock = Some(path.clone());
        }
        host_for_trigger.hide();
        wv_for_trigger.hide();
        worker_for_trigger.request_file(gen, path);
    });

    {
        let set_weak_kill = settings_win.as_weak();
        set_on_glass_kill_hotkey(move || {
            let payload = trigger_glass_kill_switch();
            let weak_inner = set_weak_kill.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = weak_inner.upgrade() {
                    sync_glass_to_settings_ui(&ui, &payload);
                }
            });
        });
    }

    log_app("Starting keyboard and mouse hooks");
    if let Err(e) = start_keyboard_hook() {
        log_app(&format!("Failed to start keyboard hook: {}", e));
    } else {
        log_app("Keyboard hook started successfully");
    }

    let ql_weak_mouse_close = quicklook_win.as_weak();
    let host_for_mouse_close = preview_host.clone();
    let wv_for_mouse_close = webview_host.clone();
    let last_path_mouse_close = Arc::clone(&last_applied_path);
    let smooth_mouse_close = Arc::clone(&smooth_scroll_remaining);
    set_on_mouse_close(move || {
        next_preview_gen();
        *last_path_mouse_close.lock().unwrap() = None;
        host_for_mouse_close.hide();
        wv_for_mouse_close.hide();
        let ql_weak_inner = ql_weak_mouse_close.clone();
        let smooth_inner = Arc::clone(&smooth_mouse_close);
        let _ = slint::invoke_from_event_loop(move || {
            reset_smooth_scroll(&smooth_inner);
            if let Some(hwnd) = get_quicklook_hwnd() {
                ensure_quicklook_noactivate(hwnd);
            }
            if let Some(ql) = ql_weak_inner.upgrade() {
                clear_quicklook_ui_state(&ql);
                ql.hide().ok();
            }
        });
    });

    let ql_weak_mouse_wheel = quicklook_win.as_weak();
    let smooth_wheel = Arc::clone(&smooth_scroll_remaining);
    set_on_mouse_wheel(move |delta| {
        let ql_weak_inner = ql_weak_mouse_wheel.clone();
        let smooth_inner = Arc::clone(&smooth_wheel);
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ql) = ql_weak_inner.upgrade() else {
                return;
            };
            // Для PDF в режиме «По окну» — мгновенное перелистывание без инерции
            if ql.get_view_mode() == ViewMode::Pdf as i32 && !ql.get_image_actual_size() {
                ql.invoke_scroll_wheel(if delta < 0 { -1.0 } else { 1.0 });
                ql.window().request_redraw();
                return;
            }

            let add = (delta as f32 / 120.0) * 64.0;
            {
                let mut rem = smooth_inner.lock().unwrap();
                *rem = (*rem + add).clamp(-960.0, 960.0);
            }
            ensure_smooth_scroll_timer(ql_weak_inner, smooth_inner);
        });
    });

    if let Err(e) = start_mouse_hook() {
        log_app(&format!("Failed to start mouse hook: {}", e));
    } else {
        log_app("Mouse hook started successfully");
    }

    // 6. Обработчики окна настроек и оконной хромировки
    let drag_pump_timer = std::rc::Rc::new(slint::Timer::default());
    let start_settings_pump = {
        let timer = drag_pump_timer.clone();
        move || {
            let timer_inner = timer.clone();
            timer.start(
                slint::TimerMode::Repeated,
                std::time::Duration::from_millis(8),
                move || {
                    if !is_drag_resize_session_active() {
                        timer_inner.stop();
                        return;
                    }
                    update_window_drag_session();
                },
            );
        }
    };

    {
        let start_pump = start_settings_pump.clone();
        settings_win.on_window_drag_started(move || {
            if let Some(hwnd) = find_own_window_by_title("Параметры ExplorerVision") {
                start_window_drag_session(hwnd);
                start_pump();
            }
        });
    }

    settings_win.on_window_drag_moved(|| {
        update_window_drag_session();
    });

    {
        let timer_end = drag_pump_timer.clone();
        settings_win.on_window_drag_ended(move || {
            timer_end.stop();
            end_window_drag_resize_session();
        });
    }

    {
        let start_pump = start_settings_pump.clone();
        settings_win.on_window_resize_started(move |edge_code| {
            if let Some(edge) = ResizeEdge::from_index(edge_code) {
                if let Some(hwnd) = find_own_window_by_title("Параметры ExplorerVision") {
                    start_window_resize_session(hwnd, edge, 780, 520);
                    start_pump();
                }
            }
        });
    }

    settings_win.on_window_resize_moved(|| {
        update_window_resize_session();
    });

    {
        let timer_end = drag_pump_timer.clone();
        settings_win.on_window_resize_ended(move || {
            timer_end.stop();
            end_window_drag_resize_session();
        });
    }

    settings_win.on_window_minimize(|| {
        if let Some(hwnd) = find_own_window_by_title("Параметры ExplorerVision") {
            minimize_window(hwnd);
        }
    });

    {
        let set_weak_max = settings_win.as_weak();
        settings_win.on_window_toggle_maximize(move || {
            if let Some(hwnd) = find_own_window_by_title("Параметры ExplorerVision") {
                let is_max = toggle_maximize_window(hwnd);
                if let Some(ui) = set_weak_max.upgrade() {
                    ui.set_window_maximized(is_max);
                }
            }
        });
    }

    {
        let set_weak_close = settings_win.as_weak();
        settings_win.on_window_close(move || {
            if let Some(ui) = set_weak_close.upgrade() {
                ui.hide().ok();
            }
        });
    }

    {
        let reg_clone = Arc::clone(&registry_rc);
        let set_weak = settings_win.as_weak();
        settings_win.on_untag_folder_clicked(move |folder_path| {
            let p = PathBuf::from(folder_path.as_str());
            reset_item(&p).ok();
            let mut reg = reg_clone.lock().unwrap();
            reg.remove(&p);
            let _ = reg.save();
            if let Some(ui) = set_weak.upgrade() {
                let q = ui.get_folder_search_query().to_string();
                let tf = ui.get_folder_tag_filter().to_string();
                let itf = ui.get_item_type_filter();
                refresh_folders_in_settings(&ui, &reg, &q, &tf, itf);
            }
        });
    }

    settings_win.on_open_folder_clicked(|folder_path| {
        let p = PathBuf::from(folder_path.as_str());
        if p.is_file() {
            let mut cmd = std::process::Command::new("explorer");
            use std::os::windows::process::CommandExt;
            cmd.raw_arg(format!("/select,\"{}\"", p.to_string_lossy()));
            let _ = cmd.spawn();
        } else {
            let _ = std::process::Command::new("explorer").arg(folder_path.as_str()).spawn();
        }
    });

    {
        let reg_clone = Arc::clone(&registry_rc);
        let set_weak = settings_win.as_weak();
        settings_win.on_folder_filter_changed(move |query, tag_filter, type_filter| {
            if let Some(ui) = set_weak.upgrade() {
                let reg = reg_clone.lock().unwrap();
                refresh_folders_in_settings(
                    &ui,
                    &reg,
                    query.as_str(),
                    tag_filter.as_str(),
                    type_filter,
                );
            }
        });
    }

    {
        let reg_clone = Arc::clone(&registry_rc);
        let tags_clone = Arc::clone(&tags_store_rc);
        let size_svc_refresh = Arc::clone(&size_service);
        let set_weak = settings_win.as_weak();
        settings_win.on_refresh_folders_clicked(move || {
            let reg_arc = Arc::clone(&reg_clone);
            let tags_arc = Arc::clone(&tags_clone);
            let svc = Arc::clone(&size_svc_refresh);
            let weak = set_weak.clone();
            std::thread::spawn(move || {
                let paths: Vec<PathBuf> = {
                    let mut reg = reg_arc.lock().unwrap();
                    *reg = FolderRegistry::load();
                    reconcile_registry_paths(&mut reg);
                    reg.all().iter().map(|r| r.path.clone()).collect()
                };

                let mut updates: Vec<(PathBuf, u64)> = Vec::new();
                for p in paths {
                    if p.is_dir() {
                        let res = svc.get_or_compute(&p);
                        updates.push((p, res.bytes));
                    } else if p.is_file() {
                        let bytes = std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
                        updates.push((p, bytes));
                    }
                }

                {
                    let mut reg = reg_arc.lock().unwrap();
                    for rec in reg.all_mut() {
                        if let Some((_, bytes)) = updates.iter().find(|(p, _)| *p == rec.path) {
                            rec.cached_size_bytes = Some(*bytes);
                        }
                    }
                    let _ = reg.save();
                }

                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = weak.upgrade() {
                        let reg = reg_arc.lock().unwrap();
                        let store = tags_arc.lock().unwrap();
                        let q = ui.get_folder_search_query().to_string();
                        let tf = ui.get_folder_tag_filter().to_string();
                        let itf = ui.get_item_type_filter();
                        refresh_folders_in_settings(&ui, &reg, &q, &tf, itf);
                        refresh_tags_in_settings(&ui, &store, &reg);
                        sync_fx_to_settings_ui(&ui, &explorer_fx::get_config());
                    }
                });
            });
        });
    }

    {
        let tags_clone = Arc::clone(&tags_store_rc);
        let reg_for_add = Arc::clone(&registry_rc);
        let set_weak_tags = settings_win.as_weak();
        settings_win.on_add_tag_clicked(move |new_tag, color_hex| {
            let mut store = tags_clone.lock().unwrap();
            let normalized_color = normalize_color_hex(color_hex.as_str());
            if store.add_tag_with_color(new_tag.as_str(), normalized_color) {
                if let Some(ui) = set_weak_tags.upgrade() {
                    let reg = reg_for_add.lock().unwrap();
                    refresh_tags_in_settings(&ui, &store, &reg);
                }
            }
        });
    }

    {
        let tags_clone_upd = Arc::clone(&tags_store_rc);
        let reg_for_upd = Arc::clone(&registry_rc);
        let set_weak_upd = settings_win.as_weak();
        settings_win.on_update_tag_color_clicked(move |tag_name, color_hex| {
            let mut store = tags_clone_upd.lock().unwrap();
            let normalized_color = normalize_color_hex(color_hex.as_str());
            if store.set_tag_color(tag_name.as_str(), normalized_color) {
                if let Some(ui) = set_weak_upd.upgrade() {
                    let reg = reg_for_upd.lock().unwrap();
                    refresh_tags_in_settings(&ui, &store, &reg);
                }
            }
        });
    }

    {
        let tags_clone2 = Arc::clone(&tags_store_rc);
        let reg_for_del = Arc::clone(&registry_rc);
        let set_weak_tags2 = settings_win.as_weak();
        settings_win.on_delete_tag_clicked(move |tag_to_remove| {
            let mut store = tags_clone2.lock().unwrap();
            if store.remove_tag(tag_to_remove.as_str()) {
                if let Some(ui) = set_weak_tags2.upgrade() {
                    let reg = reg_for_del.lock().unwrap();
                    refresh_tags_in_settings(&ui, &store, &reg);
                }
            }
        });
    }

    {
        let set_weak_auto = settings_win.as_weak();
        settings_win.on_autostart_toggled(move |enabled| {
            if let Err(e) = set_autostart_enabled(enabled) {
                log_app(&format!("Failed to set autostart={}: {}", enabled, e));
            }
            if let Some(ui) = set_weak_auto.upgrade() {
                ui.set_autostart_enabled(is_autostart_enabled());
            }
        });
    }

    settings_win.on_quicklook_toggled(|enabled| {
        set_quicklook_enabled(enabled);
    });

    settings_win.on_clear_icon_cache_clicked(|| {
        if let Ok(app_data) = std::env::var("APPDATA") {
            let cache_dir = PathBuf::from(app_data).join("ExplorerTags").join("CustomIcons");
            if cache_dir.is_dir() {
                let _ = std::fs::remove_dir_all(&cache_dir);
                let _ = std::fs::create_dir_all(&cache_dir);
            }
        }
    });

    // Тема и акцент приложения
    {
        let set_weak_theme = settings_win.as_weak();
        let ql_weak_theme = quicklook_win.as_weak();
        settings_win.on_theme_mode_changed(move |mode_idx| {
            let mode_str = match mode_idx {
                1 => "dark",
                2 => "light",
                _ => "auto",
            };
            let mut cfg = explorer_fx::get_config();
            cfg.theme_mode = mode_str.to_string();
            let accent_str = cfg.accent_preset.clone();
            explorer_fx::update_config(cfg);

            if let (Some(sw), Some(qw)) = (set_weak_theme.upgrade(), ql_weak_theme.upgrade()) {
                apply_theme_to_windows(&sw, &qw, mode_str, &accent_str);
            }
            if let Some(hwnd) = find_own_window_by_title("Параметры ExplorerVision") {
                let is_dark = detect_theme_with_accent(mode_str, &accent_str).is_dark;
                apply_studio_window_chrome(hwnd, is_dark, true);
            }
        });
    }

    {
        let set_weak_accent = settings_win.as_weak();
        let ql_weak_accent = quicklook_win.as_weak();
        settings_win.on_accent_preset_changed(move |preset_idx| {
            let preset_str = AccentPreset::from_index(preset_idx).as_str_key().to_string();
            let mut cfg = explorer_fx::get_config();
            cfg.accent_preset = preset_str.clone();
            let mode_str = cfg.theme_mode.clone();
            explorer_fx::update_config(cfg);

            if let Some(sw) = set_weak_accent.upgrade() {
                if let Some(qw) = ql_weak_accent.upgrade() {
                    apply_theme_to_windows(&sw, &qw, &mode_str, &preset_str);
                }
            }
        });
    }

    // Автообновление через GitHub Releases (WinHTTP)
    let latest_release_rc: Arc<Mutex<Option<ReleaseInfo>>> = Arc::new(Mutex::new(None));
    let update_in_flight = Arc::new(AtomicBool::new(false));
    let last_notified_version: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));

    {
        settings_win.on_auto_check_updates_toggled(|enabled| {
            let mut cfg = explorer_fx::get_config();
            cfg.auto_check_updates = enabled;
            explorer_fx::update_config(cfg);
        });
    }

    {
        let set_weak_chk = settings_win.as_weak();
        let rel_arc = Arc::clone(&latest_release_rc);
        let flight_arc = Arc::clone(&update_in_flight);
        let notif_arc = Arc::clone(&last_notified_version);
        settings_win.on_check_updates_clicked(move || {
            spawn_update_check(
                set_weak_chk.clone(),
                Arc::clone(&rel_arc),
                Arc::clone(&flight_arc),
                Arc::clone(&notif_arc),
                false,
                true,
            );
        });
    }

    {
        let rel_arc = Arc::clone(&latest_release_rc);
        settings_win.on_open_releases_page_clicked(move || {
            let url = rel_arc
                .lock()
                .ok()
                .and_then(|g| g.as_ref().map(|r| r.html_url.clone()))
                .unwrap_or_else(|| GITHUB_RELEASES_URL.to_string());
            open_shell_target(&url);
        });
    }

    {
        let set_weak_dl = settings_win.as_weak();
        let rel_arc = Arc::clone(&latest_release_rc);
        let flight_arc = Arc::clone(&update_in_flight);
        settings_win.on_download_update_clicked(move || {
            let info_opt = rel_arc.lock().ok().and_then(|g| g.clone());
            let Some(info) = info_opt else {
                open_shell_target(GITHUB_RELEASES_URL);
                return;
            };
            if info.download_url.is_none() {
                open_shell_target(&info.html_url);
                return;
            }
            if flight_arc.swap(true, Ordering::AcqRel) {
                return;
            }
            if let Some(ui) = set_weak_dl.upgrade() {
                ui.set_update_downloading(true);
                ui.set_update_download_pct(0);
                ui.set_update_status_text(format!("Подготовка загрузки v{}...", info.version).into());
            }
            let weak_bg = set_weak_dl.clone();
            let flight_bg = Arc::clone(&flight_arc);
            std::thread::spawn(move || {
                let ver = info.version.clone();
                let res = download_update_installer(&info, |downloaded, total| {
                    let pct = total
                        .filter(|&t| t > 0)
                        .map(|t| ((downloaded.saturating_mul(100)) / t).min(100) as i32)
                        .unwrap_or(0);
                    let status = if let Some(t) = total.filter(|&t| t > 0) {
                        format!(
                            "Скачивание v{ver}: {pct}% ({} / {})",
                            format_size_human(downloaded),
                            format_size_human(t)
                        )
                    } else {
                        format!("Скачивание v{ver}: {}", format_size_human(downloaded))
                    };
                    let weak_ui = weak_bg.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = weak_ui.upgrade() {
                            ui.set_update_download_pct(pct);
                            ui.set_update_status_text(status.into());
                        }
                    });
                });
                flight_bg.store(false, Ordering::Release);
                match res {
                    Ok(installer_path) => {
                        let path_str = installer_path.to_string_lossy().to_string();
                        open_shell_target(&path_str);
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(ui) = weak_bg.upgrade() {
                                ui.set_update_downloading(false);
                                ui.set_update_download_pct(100);
                                ui.set_update_status_text(
                                    format!("Установщик v{ver} запущен").into(),
                                );
                            }
                        });
                    }
                    Err(err) => {
                        log_app(&format!("Update download error: {err}"));
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(ui) = weak_bg.upgrade() {
                                ui.set_update_downloading(false);
                                ui.set_update_status_text(
                                    format!("Ошибка загрузки обновления: {err}").into(),
                                );
                            }
                        });
                    }
                }
            });
        });
    }

    // Фоновый планировщик автообновлений (через 5 сек после старта и далее каждые 6 часов)
    {
        let set_weak_auto = settings_win.as_weak();
        let rel_auto = Arc::clone(&latest_release_rc);
        let flight_auto = Arc::clone(&update_in_flight);
        let notif_auto = Arc::clone(&last_notified_version);
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_secs(5));
            loop {
                if explorer_fx::get_config().auto_check_updates {
                    spawn_update_check(
                        set_weak_auto.clone(),
                        Arc::clone(&rel_auto),
                        Arc::clone(&flight_auto),
                        Arc::clone(&notif_auto),
                        true,
                        false,
                    );
                }
                std::thread::sleep(std::time::Duration::from_secs(6 * 60 * 60));
            }
        });
    }

    // Управление размерами папок
    {
        let set_weak_fx = settings_win.as_weak();
        let size_svc_fx = Arc::clone(&size_service);
        settings_win.on_fx_config_changed(move || {
            if let Some(ui) = set_weak_fx.upgrade() {
                let mut cfg = explorer_fx::get_config();
                let prev_size_after_name = cfg.size_column_after_name;
                cfg.folder_size_enabled = ui.get_fx_folder_size_enabled();
                cfg.io_load = IoLoadProfile::from_index(ui.get_fx_io_load());
                cfg.skip_network_drives = !ui.get_fx_include_network();
                cfg.skip_system_folders = !ui.get_fx_include_system();
                cfg.mix_folders_when_sorting = ui.get_fx_mix_sort();
                cfg.size_column_after_name = ui.get_fx_size_after_name();

                size_svc_fx.update_options(FolderSizeOptions {
                    skip_system: cfg.skip_system_folders,
                    skip_network: cfg.skip_network_drives,
                    time_budget_ms: 0,
                    io_load: cfg.io_load,
                });

                if cfg.size_column_after_name != prev_size_after_name {
                    let enabled = cfg.size_column_after_name;
                    let _ = write_size_column_after_name_pref(enabled);
                    std::thread::spawn(|| {
                        apply_latest_column_preferences();
                    });
                    ui.set_fx_columns_status_text(
                        "Шаблоны новых папок обновлены. Нажмите «Применить к открытым папкам» для уже открывавшихся."
                            .into(),
                    );
                }

                explorer_fx::update_config(cfg);
            }
        });
    }

    {
        let set_weak_apply_cols = settings_win.as_weak();
        settings_win.on_apply_columns_to_open_folders_clicked(move || {
            let Some(ui) = set_weak_apply_cols.upgrade() else {
                return;
            };
            if ui.get_fx_columns_apply_busy() {
                return;
            }
            let size_after_name = ui.get_fx_size_after_name();
            ui.set_fx_columns_apply_busy(true);
            ui.set_fx_columns_confirm_pending(false);
            ui.set_fx_columns_status_text(
                "Сброс кэша видов папок и перезапуск Проводника Windows...".into(),
            );
            let weak = set_weak_apply_cols.clone();
            std::thread::spawn(move || {
                let res = restart_explorer_and_apply_folder_views(size_after_name);
                hook_injector::trigger_immediate_reattach();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = weak.upgrade() {
                        ui.set_fx_columns_apply_busy(false);
                        match res {
                            Ok(()) => ui.set_fx_columns_status_text(
                                "Готово: порядок столбцов применён, Проводник перезапущен.".into(),
                            ),
                            Err(err) => ui.set_fx_columns_status_text(
                                format!("Ошибка перезапуска: {err}").into(),
                            ),
                        }
                    }
                });
            });
        });
    }

    {
        let size_svc_clear = Arc::clone(&size_service);
        settings_win.on_clear_size_cache_clicked(move || {
            size_svc_clear.clear_cache();
        });
    }

    {
        let set_weak_attach = settings_win.as_weak();
        settings_win.on_attach_explorer_hooks_clicked(move || {
            let weak = set_weak_attach.clone();
            std::thread::spawn(move || {
                let st = hook_injector::attach_to_all_explorers(true);
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = weak.upgrade() {
                        ui.set_native_hooks_status_text(st.status_text.into());
                    }
                });
            });
        });
    }

    // Управление Стеклом (DirectComposition, <16ms live IPC, пресеты и kill-switch)
    let glass_save_timer = std::rc::Rc::new(slint::Timer::default());
    let glass_tb_preview_timer = std::rc::Rc::new(slint::Timer::default());

    {
        let set_weak_tab = settings_win.as_weak();
        let tb_timer = std::rc::Rc::clone(&glass_tb_preview_timer);
        settings_win.on_tab_changed(move |tab| {
            if let Some(ui) = set_weak_tab.upgrade() {
                if tab == 2 {
                    sync_glass_to_settings_ui(&ui, &current_glass_payload());
                } else {
                    clear_taskbar_preview(&ui, &tb_timer);
                    if tab == 4 {
                        ui.set_autostart_enabled(is_autostart_enabled());
                    }
                }
            }
        });
    }

    {
        let set_weak_mode = settings_win.as_weak();
        let tb_timer = std::rc::Rc::clone(&glass_tb_preview_timer);
        settings_win.on_glass_mode_selected(move |mode_idx| {
            let target = glass_ui::index_to_mode(mode_idx);
            let mut fx = explorer_fx::get_config();
            let (payload, fx_changed) = if let Ok(mut guard) = glass_state_lock().lock() {
                guard.preview_taskbar_state = None;
                if target == ExplorerBackdropMode::Glass {
                    guard.kill_switch = false;
                }
                let fx_changed = glass_ui::reconcile_mode_selection(target, &mut guard.config, &mut fx);
                if target == ExplorerBackdropMode::Glass {
                    if fx_changed {
                        explorer_fx::update_config(fx.clone());
                    }
                    let _ = save_glass_config(&guard.config);
                    publish_glass_and_notify_targets(&guard);
                } else {
                    let _ = save_glass_config(&guard.config);
                    publish_glass_and_notify_targets(&guard);
                    if fx_changed {
                        explorer_fx::update_config(fx.clone());
                    }
                }
                (guard.clone(), fx_changed)
            } else {
                (current_glass_payload(), false)
            };

            tb_timer.stop();
            if let Some(ui) = set_weak_mode.upgrade() {
                ui.set_glass_taskbar_preview_hint(TASKBAR_PREVIEW_DEFAULT_HINT.into());
                if fx_changed {
                    sync_fx_to_settings_ui(&ui, &fx);
                }
                sync_glass_to_settings_ui(&ui, &payload);
            }
        });
    }

    {
        let set_weak_cfg = settings_win.as_weak();
        let save_timer = std::rc::Rc::clone(&glass_save_timer);
        settings_win.on_glass_config_changed(move || {
            if let Some(ui) = set_weak_cfg.upgrade() {
                if let Ok(mut guard) = glass_state_lock().lock() {
                    guard.config = read_glass_config_from_ui(&ui, &guard.config);
                    publish_glass_and_notify_targets(&guard);
                }
                save_timer.start(
                    slint::TimerMode::SingleShot,
                    std::time::Duration::from_millis(250),
                    move || {
                        let cfg = current_glass_payload().config;
                        let _ = save_glass_config(&cfg);
                    },
                );
            }
        });
    }

    {
        let set_weak_tint_theme = settings_win.as_weak();
        settings_win.on_glass_tint_theme_switched(move |_theme_idx| {
            if let Some(ui) = set_weak_tint_theme.upgrade() {
                sync_glass_to_settings_ui(&ui, &current_glass_payload());
            }
        });
    }

    {
        let set_weak_hex = settings_win.as_weak();
        settings_win.on_glass_tint_hex_applied(move |raw_hex| {
            if let Some(ui) = set_weak_hex.upgrade() {
                let theme_idx = ui.get_glass_tint_theme();
                let payload = if let Some([r, g, b]) = glass_ui::parse_tint_hex(raw_hex.as_str()) {
                    if let Ok(mut guard) = glass_state_lock().lock() {
                        if theme_idx == 1 {
                            guard.config.light_tint.r = r;
                            guard.config.light_tint.g = g;
                            guard.config.light_tint.b = b;
                        } else {
                            guard.config.dark_tint.r = r;
                            guard.config.dark_tint.g = g;
                            guard.config.dark_tint.b = b;
                        }
                        guard.config = guard.config.clamped();
                        let _ = publish_glass_state(&guard);
                        let _ = save_glass_config(&guard.config);
                        guard.clone()
                    } else {
                        current_glass_payload()
                    }
                } else {
                    current_glass_payload()
                };
                sync_glass_to_settings_ui(&ui, &payload);
            }
        });
    }

    {
        let set_weak_tb = settings_win.as_weak();
        let tb_timer = std::rc::Rc::clone(&glass_tb_preview_timer);
        settings_win.on_glass_taskbar_profile_switched(move |state_idx| {
            if let Some(ui) = set_weak_tb.upgrade() {
                sync_glass_to_settings_ui(&ui, &current_glass_payload());
                schedule_taskbar_preview(&ui, state_idx, &tb_timer);
            }
        });
    }

    {
        let set_weak_per_state = settings_win.as_weak();
        let tb_timer = std::rc::Rc::clone(&glass_tb_preview_timer);
        settings_win.on_glass_taskbar_per_state_toggled(move |enabled| {
            tb_timer.stop();
            let payload = if let Ok(mut guard) = glass_state_lock().lock() {
                guard.config.taskbar.per_state_profiles = enabled;
                guard.preview_taskbar_state = None;
                let _ = publish_glass_state(&guard);
                let _ = save_glass_config(&guard.config);
                guard.clone()
            } else {
                current_glass_payload()
            };
            if let Some(ui) = set_weak_per_state.upgrade() {
                ui.set_glass_taskbar_preview_hint(TASKBAR_PREVIEW_DEFAULT_HINT.into());
                sync_glass_to_settings_ui(&ui, &payload);
            }
        });
    }

    {
        let set_weak_tb_cfg = settings_win.as_weak();
        let save_timer = std::rc::Rc::clone(&glass_save_timer);
        let tb_timer = std::rc::Rc::clone(&glass_tb_preview_timer);
        settings_win.on_glass_taskbar_config_changed(move || {
            if let Some(ui) = set_weak_tb_cfg.upgrade() {
                let state_idx = ui.get_glass_taskbar_state_tab();
                let is_per_state = if let Ok(mut guard) = glass_state_lock().lock() {
                    guard.config = read_glass_config_from_ui(&ui, &guard.config);
                    if guard.config.taskbar.per_state_profiles {
                        guard.preview_taskbar_state = Some(state_idx.clamp(0, 3) as u8);
                    } else {
                        guard.preview_taskbar_state = None;
                    }
                    let _ = publish_glass_state(&guard);
                    guard.config.taskbar.per_state_profiles
                } else {
                    false
                };
                if is_per_state {
                    update_taskbar_preview_hint(&ui, state_idx);
                    restart_taskbar_preview_timer(&ui, &tb_timer);
                } else {
                    tb_timer.stop();
                    ui.set_glass_taskbar_preview_hint(TASKBAR_PREVIEW_DEFAULT_HINT.into());
                }
                save_timer.start(
                    slint::TimerMode::SingleShot,
                    std::time::Duration::from_millis(250),
                    move || {
                        let cfg = current_glass_payload().config;
                        let _ = save_glass_config(&cfg);
                    },
                );
            }
        });
    }

    {
        let set_weak_preset = settings_win.as_weak();
        settings_win.on_glass_preset_clicked(move |preset_idx| {
            let mut fx = explorer_fx::get_config();
            let (payload, fx_changed) = if let Ok(mut guard) = glass_state_lock().lock() {
                glass_ui::apply_glass_preset(&mut guard.config, preset_idx);
                guard.kill_switch = false;
                let fx_changed = glass_ui::reconcile_mode_selection(
                    ExplorerBackdropMode::Glass,
                    &mut guard.config,
                    &mut fx,
                );
                if fx_changed {
                    explorer_fx::update_config(fx.clone());
                }
                let _ = save_glass_config(&guard.config);
                publish_glass_and_notify_targets(&guard);
                (guard.clone(), fx_changed)
            } else {
                (current_glass_payload(), false)
            };

            if let Some(ui) = set_weak_preset.upgrade() {
                if fx_changed {
                    sync_fx_to_settings_ui(&ui, &fx);
                }
                sync_glass_to_settings_ui(&ui, &payload);
            }
        });
    }

    {
        let set_weak_glass_reset = settings_win.as_weak();
        settings_win.on_glass_reset_defaults_clicked(move || {
            let payload = if let Ok(mut guard) = glass_state_lock().lock() {
                let keep_mode = guard.config.mode;
                guard.config = GlassConfig::default();
                guard.config.mode = keep_mode;
                guard.kill_switch = false;
                let _ = save_glass_config(&guard.config);
                publish_glass_and_notify_targets(&guard);
                guard.clone()
            } else {
                current_glass_payload()
            };

            if let Some(ui) = set_weak_glass_reset.upgrade() {
                sync_glass_to_settings_ui(&ui, &payload);
            }
        });
    }

    {
        let set_weak_kill_btn = settings_win.as_weak();
        let tb_timer = std::rc::Rc::clone(&glass_tb_preview_timer);
        settings_win.on_glass_kill_switch_clicked(move || {
            tb_timer.stop();
            let payload = trigger_glass_kill_switch();
            if let Some(ui) = set_weak_kill_btn.upgrade() {
                ui.set_glass_taskbar_preview_hint(TASKBAR_PREVIEW_DEFAULT_HINT.into());
                sync_glass_to_settings_ui(&ui, &payload);
            }
        });
    }

    // 7. Действия системного трея
    let set_weak_tray = settings_win.as_weak();
    let ql_weak_tray = quicklook_win.as_weak();
    let reg_for_show = Arc::clone(&registry_rc);
    let tags_for_show = Arc::clone(&tags_store_rc);
    let rel_for_tray = Arc::clone(&latest_release_rc);
    let flight_for_tray = Arc::clone(&update_in_flight);
    let notif_for_tray = Arc::clone(&last_notified_version);

    set_tray_action_callback(move |cmd| {
        match cmd {
            1001 | 1004 | 1005 => {
                let target_tab = if cmd == 1004 || cmd == 1005 {
                    Some(4)
                } else {
                    None
                };
                let run_manual_check = cmd == 1004;
                let set_weak_inner = set_weak_tray.clone();
                let ql_weak_inner = ql_weak_tray.clone();
                let reg_inner = Arc::clone(&reg_for_show);
                let tags_inner = Arc::clone(&tags_for_show);
                let rel_inner = Arc::clone(&rel_for_tray);
                let flight_inner = Arc::clone(&flight_for_tray);
                let notif_inner = Arc::clone(&notif_for_tray);
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = set_weak_inner.upgrade() {
                        let fx = explorer_fx::get_config();
                        if let Some(ql) = ql_weak_inner.upgrade() {
                            apply_theme_to_windows(&ui, &ql, &fx.theme_mode, &fx.accent_preset);
                        }

                        let mut reg = reg_inner.lock().unwrap();
                        *reg = FolderRegistry::load();
                        reconcile_registry_paths(&mut reg);

                        let mut store = tags_inner.lock().unwrap();
                        *store = TagsStore::load();

                        let q = ui.get_folder_search_query().to_string();
                        let tf = ui.get_folder_tag_filter().to_string();
                        let itf = ui.get_item_type_filter();
                        refresh_folders_in_settings(&ui, &reg, &q, &tf, itf);
                        refresh_tags_in_settings(&ui, &store, &reg);
                        ui.set_autostart_enabled(is_autostart_enabled());
                        sync_fx_to_settings_ui(&ui, &fx);
                        sync_glass_to_settings_ui(&ui, &current_glass_payload());
                        if let Some(tab_idx) = target_tab {
                            ui.set_active_tab(tab_idx);
                        }
                        ui.show().ok();

                        if let Some(hwnd) = find_own_window_by_title("Параметры ExplorerVision") {
                            let is_dark = detect_theme_with_accent(&fx.theme_mode, &fx.accent_preset).is_dark;
                            apply_studio_window_chrome(hwnd, is_dark, true);
                            ensure_settings_window_visible_and_repainted(&ui, hwnd, is_dark);
                        }

                        if run_manual_check {
                            spawn_update_check(
                                ui.as_weak(),
                                rel_inner,
                                flight_inner,
                                notif_inner,
                                false,
                                true,
                            );
                        }
                    }
                });
            }
            1002 => {
                let icons = find_icons_directory();
                let _ = std::process::Command::new("explorer").arg(icons).spawn();
            }
            1003 => {
                let _ = slint::invoke_from_event_loop(|| {
                    stop_keyboard_hook();
                    stop_mouse_hook();
                    explorer_fx::stop_explorer_fx_controller();
                    let _ = slint::quit_event_loop();
                });
            }
            _ => {}
        }
    });

    log_app("Entering slint::run_event_loop_until_quit");
    let res = slint::run_event_loop_until_quit();
    log_app(&format!("slint::run_event_loop_until_quit returned: {:?}", res));
    size_service.flush_to_disk();
    stop_keyboard_hook();
    stop_mouse_hook();
    explorer_fx::stop_explorer_fx_controller();

    res.map_err(|e| Box::new(e) as Box<dyn std::error::Error>)
}

fn open_shell_target(target: &str) {
    let op = HSTRING::from("open");
    let file = HSTRING::from(target);
    unsafe {
        let _ = ShellExecuteW(
            None,
            &op,
            &file,
            None,
            None,
            windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL,
        );
    }
}

fn spawn_update_check(
    settings_weak: slint::Weak<SettingsWindow>,
    latest_release: Arc<Mutex<Option<ReleaseInfo>>>,
    in_flight: Arc<AtomicBool>,
    last_notified_version: Arc<Mutex<Option<String>>>,
    notify_balloon: bool,
    show_up_to_date_status: bool,
) {
    if in_flight.swap(true, Ordering::AcqRel) {
        return;
    }

    if show_up_to_date_status {
        let weak_init = settings_weak.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(ui) = weak_init.upgrade() {
                ui.set_update_checking(true);
                ui.set_update_status_text("Проверка обновлений на GitHub...".into());
            }
        });
    }

    std::thread::spawn(move || {
        let result = check_for_updates(APP_VERSION);
        in_flight.store(false, Ordering::Release);

        match result {
            Ok(UpdateCheckOutcome::UpdateAvailable(info)) => {
                let ver = info.version.clone();
                let notes = info.notes.clone();
                let size_str = info
                    .asset_size
                    .map(|b| format!(" ({})", format_size_human(b)))
                    .unwrap_or_default();
                let status = format!("Доступна новая версия v{ver}{size_str}");

                if let Ok(mut guard) = latest_release.lock() {
                    *guard = Some(info);
                }

                let should_notify = if notify_balloon {
                    let mut notified = last_notified_version.lock().ok();
                    if let Some(ref mut prev) = notified {
                        if prev.as_deref() == Some(ver.as_str()) {
                            false
                        } else {
                            **prev = Some(ver.clone());
                            true
                        }
                    } else {
                        false
                    }
                } else {
                    false
                };

                if should_notify {
                    show_tray_balloon(
                        "Доступно обновление ExplorerVision",
                        &format!("Вышла версия v{ver}. Нажмите, чтобы скачать и установить."),
                    );
                }

                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = settings_weak.upgrade() {
                        ui.set_update_checking(false);
                        ui.set_update_available(true);
                        ui.set_update_latest_version(ver.into());
                        ui.set_update_status_text(status.into());
                        ui.set_update_notes_text(notes.into());
                        ui.set_update_banner_dismissed(false);
                    }
                });
            }
            Ok(UpdateCheckOutcome::UpToDate { current, .. }) => {
                if let Ok(mut guard) = latest_release.lock() {
                    *guard = None;
                }
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = settings_weak.upgrade() {
                        ui.set_update_checking(false);
                        ui.set_update_available(false);
                        ui.set_update_latest_version("".into());
                        ui.set_update_notes_text("".into());
                        if show_up_to_date_status {
                            ui.set_update_status_text(
                                format!("Установлена актуальная версия v{current}").into(),
                            );
                        }
                    }
                });
            }
            Err(err) => {
                log_app(&format!("Update check failed: {err}"));
                if show_up_to_date_status {
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = settings_weak.upgrade() {
                            ui.set_update_checking(false);
                            ui.set_update_status_text(
                                format!("Не удалось проверить обновления: {err}").into(),
                            );
                        }
                    });
                }
            }
        }
    });
}

fn reconcile_registry_paths(registry: &mut FolderRegistry) -> bool {
    reconcile_registry_with_disk(registry)
}

fn raw_to_slint_image(raw: RawImageData) -> slint::Image {
    let buffer = SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(
        &raw.rgba,
        raw.width,
        raw.height,
    );
    if raw.premultiplied {
        slint::Image::from_rgba8_premultiplied(buffer)
    } else {
        slint::Image::from_rgba8(buffer)
    }
}

fn clear_quicklook_ui_state(ql: &QuickLookWindow) {
    ql.set_view_mode(ViewMode::WebView as i32);
    ql.set_loading_message("".into());
    ql.set_image_preview(slint::Image::default());
    ql.set_image_width(0);
    ql.set_image_height(0);
    ql.set_page_index(0);
    ql.set_page_count(0);
    ql.set_can_toggle_code(false);
    ql.set_show_source_code(false);
    ql.set_code_lines(ModelRc::new(VecModel::from(Vec::<HighlightLine>::new())));
    ql.set_doc_blocks(ModelRc::new(VecModel::from(Vec::<DocBlock>::new())));
    ql.set_zip_entries(ModelRc::new(VecModel::from(Vec::<ZipEntryItem>::new())));
    ql.window().request_redraw();
}

fn apply_preview_to_ui(ql: &QuickLookWindow, preview: FilePreviewData) {
    ql.set_image_actual_size(false);
    ql.set_show_source_code(false);
    ql.invoke_reset_scroll();

    ql.set_file_name(preview.file_name.into());
    ql.set_file_path(preview.file_path.into());
    ql.set_file_size(preview.file_size.into());
    ql.set_metadata_badge(preview.metadata_badge.into());
    ql.set_file_icon(preview.file_icon.into());

    if let Some(icon_raw) = preview.file_icon_image {
        ql.set_file_icon_image(raw_to_slint_image(icon_raw));
        ql.set_has_file_icon_image(true);
    } else {
        ql.set_has_file_icon_image(false);
    }

    if let Some(app_raw) = preview.open_app_icon {
        ql.set_open_app_icon(raw_to_slint_image(app_raw));
        ql.set_has_open_app_icon(true);
    } else {
        ql.set_has_open_app_icon(false);
    }

    ql.set_view_mode(preview.view_mode as i32);

    if let Some(img_raw) = preview.image {
        ql.set_image_preview(raw_to_slint_image(img_raw));
    }
    ql.set_image_width(preview.image_width as i32);
    ql.set_image_height(preview.image_height as i32);
    ql.set_has_transparency(preview.has_transparency);
    ql.set_page_index(preview.page_index as i32);
    ql.set_page_count(preview.page_count as i32);

    ql.set_code_lines(to_slint_code_lines(preview.code_lines));
    ql.set_code_language(preview.code_language.into());
    ql.set_code_stats(preview.code_stats.into());

    let doc_items: Vec<DocBlock> = preview
        .doc_blocks
        .into_iter()
        .map(|b| DocBlock {
            kind: b.kind as i32,
            text: b.text.into(),
            prefix: b.prefix.into(),
            indent: b.indent_level as i32,
        })
        .collect();
    ql.set_doc_blocks(ModelRc::new(VecModel::from(doc_items)));
    ql.set_can_toggle_code(preview.can_toggle_code);
    ql.set_toggle_preview_label(preview.toggle_preview_label.into());

    ql.set_zip_summary(preview.zip_summary.into());
    let zip_items: Vec<ZipEntryItem> = preview
        .zip_entries
        .into_iter()
        .map(|e| ZipEntryItem {
            name: e.name.into(),
            size: e.size_formatted.into(),
            is_dir: e.is_dir,
        })
        .collect();
    ql.set_zip_entries(ModelRc::new(VecModel::from(zip_items)));

    ql.set_folder_items_count(preview.folder_items_count as i32);
    ql.set_folder_total_size(preview.folder_total_size.into());
    ql.set_folder_tag(preview.folder_tag.into());
    ql.set_folder_details(preview.folder_details.into());

    ql.set_media_title(preview.media_title.into());
    ql.set_media_info(preview.media_info.into());
    ql.set_action_button_text(preview.action_button_text.into());
}

thread_local! {
    static SMOOTH_SCROLL_TIMER: std::cell::RefCell<Option<slint::Timer>> = const { std::cell::RefCell::new(None) };
}

fn reset_smooth_scroll(remaining: &Arc<Mutex<f32>>) {
    *remaining.lock().unwrap() = 0.0;
    SMOOTH_SCROLL_TIMER.with(|cell| {
        if let Some(t) = cell.borrow().as_ref() {
            t.stop();
        }
    });
}

fn ensure_smooth_scroll_timer(
    ql_weak: slint::Weak<QuickLookWindow>,
    remaining: Arc<Mutex<f32>>,
) {
    SMOOTH_SCROLL_TIMER.with(|cell| {
        let mut slot = cell.borrow_mut();
        let timer = slot.get_or_insert_with(slint::Timer::default);
        if timer.running() {
            return;
        }
        timer.start(
            slint::TimerMode::Repeated,
            std::time::Duration::from_millis(16),
            move || {
                let Some(ql) = ql_weak.upgrade() else {
                    *remaining.lock().unwrap() = 0.0;
                    SMOOTH_SCROLL_TIMER.with(|c| {
                        if let Some(t) = c.borrow().as_ref() {
                            t.stop();
                        }
                    });
                    return;
                };
                let step = {
                    let mut rem = remaining.lock().unwrap();
                    if rem.abs() < 0.6 {
                        let s = *rem;
                        *rem = 0.0;
                        SMOOTH_SCROLL_TIMER.with(|c| {
                            if let Some(t) = c.borrow().as_ref() {
                                t.stop();
                            }
                        });
                        s
                    } else {
                        let s = *rem * 0.28;
                        *rem -= s;
                        s
                    }
                };
                if step.abs() > 0.01 {
                    ql.invoke_scroll_wheel(step);
                    ql.window().request_redraw();
                }
            },
        );
    });
}

fn restore_explorer_focus_if_needed() {
    // SAFETY: Проверка текущего активного окна и возврат фокуса Проводнику при закрытии QuickLook.
    unsafe {
        let fg = GetForegroundWindow();
        if is_our_quicklook_window(fg) {
            let exp = get_last_explorer_hwnd();
            if !exp.0.is_null() {
                let _ = SetForegroundWindow(exp);
            }
        }
    }
}

static ORIG_QL_WNDPROC: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);
static SUBCLASSED_QL_HWND: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

fn install_quicklook_wheel_subclass(hwnd: HWND) {
    let raw = hwnd.0 as isize;
    if raw == 0 || SUBCLASSED_QL_HWND.load(std::sync::atomic::Ordering::Acquire) == raw {
        return;
    }
    // SAFETY: Подменяем WndProc собственного окна QuickLook для перехвата WM_MOUSEWHEEL / WM_VSCROLL
    // (включая тачпад Synaptics SynTPEnh, который обходит WH_MOUSE_LL).
    unsafe {
        let prev = SetWindowLongPtrW(hwnd, GWLP_WNDPROC, ql_wheel_wnd_proc as *const () as isize);
        if prev != 0 {
            ORIG_QL_WNDPROC.store(prev, std::sync::atomic::Ordering::Release);
            SUBCLASSED_QL_HWND.store(raw, std::sync::atomic::Ordering::Release);
        }
    }
}

unsafe extern "system" fn ql_wheel_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    const WM_KEYDOWN_WIN: u32 = 0x0100;
    const WM_MOUSEWHEEL_WIN: u32 = 0x020A;
    const WM_POINTERWHEEL_WIN: u32 = 0x024E;
    const WM_VSCROLL_WIN: u32 = 0x0115;

    if msg == WM_KEYDOWN_WIN
        && (wparam.0 == 0x20 || wparam.0 == 0x1B)
        && is_quicklook_open()
    {
        trigger_quicklook_close_from_window();
        return LRESULT(0);
    }

    if msg == WM_MOUSEWHEEL_WIN || msg == WM_POINTERWHEEL_WIN {
        let delta = ((wparam.0 >> 16) as u16) as i16;
        dispatch_mouse_wheel(delta);
        return LRESULT(0);
    }

    if msg == WM_VSCROLL_WIN {
        let code = (wparam.0 & 0xFFFF) as u32;
        let delta: i16 = match code {
            0 /* SB_LINEUP */ => 120,
            1 /* SB_LINEDOWN */ => -120,
            2 /* SB_PAGEUP */ => 360,
            3 /* SB_PAGEDOWN */ => -360,
            _ => 0,
        };
        if delta != 0 {
            dispatch_mouse_wheel(delta);
            return LRESULT(0);
        }
    }

    let orig_raw = ORIG_QL_WNDPROC.load(std::sync::atomic::Ordering::Acquire);
    if orig_raw != 0 {
        // SAFETY: `orig_raw` — оригинальная WndProc окна QuickLook, сохранённая из SetWindowLongPtrW.
        let orig_proc: WNDPROC = unsafe { std::mem::transmute(orig_raw) };
        // SAFETY: Передача необработанных сообщений оригинальной WndProc.
        return unsafe { CallWindowProcW(orig_proc, hwnd, msg, wparam, lparam) };
    }
    LRESULT(0)
}

fn ensure_quicklook_noactivate(hwnd: HWND) {
    // SAFETY: Добавление WS_EX_NOACTIVATE на собственное окно QuickLook.
    unsafe {
        let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let flag = WS_EX_NOACTIVATE.0 as isize;
        if (ex_style & flag) == 0 {
            let _ = SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex_style | flag);
        }
    }
}

fn clear_quicklook_noactivate(hwnd: HWND) {
    // SAFETY: Снятие WS_EX_NOACTIVATE после безопасного показа окна, чтобы тачпад и клики работали.
    unsafe {
        let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let flag = WS_EX_NOACTIVATE.0 as isize;
        if (ex_style & flag) != 0 {
            let _ = SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex_style & !flag);
        }
    }
}

const QL_HEADER_HEIGHT_LOGICAL: f32 = 46.0;

fn viewport_screen_rect(hwnd: HWND) -> RECT {
    // SAFETY: Запрос границ окна и DPI для расчёта области контента под шапкой.
    unsafe {
        let mut rc = RECT::default();
        let _ = GetWindowRect(hwnd, &mut rc);
        let dpi = GetDpiForWindow(hwnd);
        let scale = if dpi > 0 { dpi as f32 / 96.0 } else { 1.0 };
        let header_px = (QL_HEADER_HEIGHT_LOGICAL * scale).round() as i32 + 1;
        RECT {
            left: rc.left + 1,
            top: rc.top + header_px,
            right: (rc.right - 1).max(rc.left + 2),
            bottom: (rc.bottom - 1).max(rc.top + header_px + 1),
        }
    }
}

fn to_slint_code_lines(lines: Vec<quick_look::HighlightLineData>) -> ModelRc<HighlightLine> {
    let code_models: Vec<HighlightLine> = lines
        .into_iter()
        .map(|l| {
            let spans: Vec<HighlightSpan> = l
                .spans
                .into_iter()
                .map(|s| HighlightSpan {
                    text: s.text.into(),
                    color: slint::Color::from_rgb_u8(s.color_rgb[0], s.color_rgb[1], s.color_rgb[2]),
                })
                .collect();
            HighlightLine {
                line_number: l.line_number as i32,
                spans: ModelRc::new(VecModel::from(spans)),
            }
        })
        .collect();
    ModelRc::new(VecModel::from(code_models))
}

fn apply_theme_to_windows(
    settings: &SettingsWindow,
    ql: &QuickLookWindow,
    theme_mode: &str,
    accent_preset: &str,
) {
    let theme = detect_theme_with_accent(theme_mode, accent_preset);
    let accent = slint::Color::from_rgb_u8(theme.accent_rgb[0], theme.accent_rgb[1], theme.accent_rgb[2]);
    settings.set_dark_mode(theme.is_dark);
    settings.set_accent_color(accent);
    apply_theme_to_quicklook(ql, theme_mode, accent_preset);
}

fn apply_theme_to_quicklook(ql: &QuickLookWindow, theme_mode: &str, accent_preset: &str) {
    let theme = detect_theme_with_accent(theme_mode, accent_preset);
    let accent = slint::Color::from_rgb_u8(theme.accent_rgb[0], theme.accent_rgb[1], theme.accent_rgb[2]);
    ql.set_dark_mode(theme.is_dark);
    ql.set_accent_color(accent);
}

fn sync_fx_to_settings_ui(ui: &SettingsWindow, cfg: &ExplorerFxConfig) {
    ui.set_fx_folder_size_enabled(cfg.folder_size_enabled);
    ui.set_fx_io_load(cfg.io_load.as_index());
    ui.set_fx_include_network(!cfg.skip_network_drives);
    ui.set_fx_include_system(!cfg.skip_system_folders);
    ui.set_fx_mix_sort(cfg.mix_folders_when_sorting);
    ui.set_fx_size_after_name(cfg.size_column_after_name);
    ui.set_theme_mode(match cfg.theme_mode.as_str() {
        "dark" => 1,
        "light" => 2,
        _ => 0,
    });
    ui.set_accent_preset(AccentPreset::from_str_key(&cfg.accent_preset).as_index());
    ui.set_auto_check_updates(cfg.auto_check_updates);

    let ev_status = if is_everything_ipc_available() {
        "Voidtools Everything: подключён (мгновенные размеры папок)"
    } else {
        "Everything не обнаружен: постоянный кэш на диске и точечное отслеживание ФС"
    };
    ui.set_everything_status_text(ev_status.into());

    let hooks_status = hook_injector::get_native_hooks_status();
    ui.set_native_hooks_status_text(hooks_status.status_text.into());
}

const TASKBAR_PREVIEW_DEFAULT_HINT: &str =
    "Выберите состояние — панель задач сразу покажет предпросмотр его настроек";

fn taskbar_state_label(idx: i32) -> &'static str {
    match idx {
        1 => "Обычные окна",
        2 => "Развёрнутое",
        3 => "Пуск / Поиск",
        _ => "Рабочий стол",
    }
}

fn update_taskbar_preview_hint(ui: &SettingsWindow, state_idx: i32) {
    let hint = format!(
        "Предпросмотр: «{}» (автовозврат к автоопределению через 6 сек)",
        taskbar_state_label(state_idx)
    );
    ui.set_glass_taskbar_preview_hint(hint.into());
}

fn restart_taskbar_preview_timer(ui: &SettingsWindow, timer: &std::rc::Rc<slint::Timer>) {
    let weak = ui.as_weak();
    timer.start(
        slint::TimerMode::SingleShot,
        std::time::Duration::from_secs(6),
        move || {
            if let Ok(mut guard) = glass_state_lock().lock() {
                if guard.preview_taskbar_state.is_some() {
                    guard.preview_taskbar_state = None;
                    let _ = publish_glass_state(&guard);
                }
            }
            if let Some(w) = weak.upgrade() {
                w.set_glass_taskbar_preview_hint(TASKBAR_PREVIEW_DEFAULT_HINT.into());
            }
        },
    );
}

fn schedule_taskbar_preview(
    ui: &SettingsWindow,
    state_idx: i32,
    timer: &std::rc::Rc<slint::Timer>,
) {
    if let Ok(mut guard) = glass_state_lock().lock() {
        guard.preview_taskbar_state = Some(state_idx.clamp(0, 3) as u8);
        let _ = publish_glass_state(&guard);
    }
    update_taskbar_preview_hint(ui, state_idx);
    restart_taskbar_preview_timer(ui, timer);
}

fn clear_taskbar_preview(ui: &SettingsWindow, timer: &std::rc::Rc<slint::Timer>) {
    timer.stop();
    if let Ok(mut guard) = glass_state_lock().lock() {
        if guard.preview_taskbar_state.is_some() {
            guard.preview_taskbar_state = None;
            let _ = publish_glass_state(&guard);
        }
    }
    ui.set_glass_taskbar_preview_hint(TASKBAR_PREVIEW_DEFAULT_HINT.into());
}

fn trigger_glass_kill_switch() -> GlassLivePayload {
    if let Ok(mut guard) = glass_state_lock().lock() {
        guard.kill_switch = true;
        guard.preview_taskbar_state = None;
        guard.config.mode = ExplorerBackdropMode::Off;
        let _ = save_glass_config(&guard.config);
        publish_glass_and_notify_targets(&guard);
        guard.clone()
    } else {
        current_glass_payload()
    }
}

fn sync_glass_to_settings_ui(ui: &SettingsWindow, payload: &GlassLivePayload) {
    let cfg = payload.config.clamped();
    let mode_idx = match cfg.mode {
        ExplorerBackdropMode::Glass => 2,
        ExplorerBackdropMode::Layered | ExplorerBackdropMode::Off => 0,
    };
    ui.set_glass_mode(mode_idx);
    ui.set_glass_kill_switch_active(payload.kill_switch);
    let (badge, detail) = glass_ui::format_backend_status(&payload.capability, payload.kill_switch);
    ui.set_glass_backend_badge(badge.into());
    ui.set_glass_backend_detail(detail.into());

    ui.set_glass_blur_radius(cfg.blur_radius.round() as i32);
    ui.set_glass_saturation_pct((cfg.saturation * 100.0).round() as i32);
    ui.set_glass_corner_radius(cfg.corner_radius.round() as i32);
    ui.set_glass_noise_pattern(glass_ui::noise_to_index(cfg.noise_pattern));
    ui.set_glass_noise_intensity_pct((cfg.noise_intensity * 100.0).round() as i32);
    ui.set_glass_highlight_enabled(cfg.highlight_enabled);
    ui.set_glass_highlight_opacity_pct((cfg.highlight_opacity * 100.0).round() as i32);

    let tint = if ui.get_glass_tint_theme() == 1 {
        cfg.light_tint
    } else {
        cfg.dark_tint
    };
    ui.set_glass_tint_hex(glass_ui::format_rgb_hex(tint.r, tint.g, tint.b).into());
    ui.set_glass_tint_preview_color(slint::Color::from_rgb_u8(tint.r, tint.g, tint.b));
    ui.set_glass_tint_opacity_pct((tint.opacity * 100.0).round() as i32);

    ui.set_glass_taskbar_enabled(cfg.taskbar.enabled);
    ui.set_glass_taskbar_per_state(cfg.taskbar.per_state_profiles);
    ui.set_glass_taskbar_animation_ms(cfg.taskbar.animation_ms as i32);
    let profile = if cfg.taskbar.per_state_profiles {
        glass_ui::taskbar_profile_for_index(&cfg, ui.get_glass_taskbar_state_tab())
    } else {
        cfg.taskbar.normal
    };
    ui.set_glass_tb_blur_radius(profile.blur_radius.round() as i32);
    ui.set_glass_tb_tint_opacity_pct((profile.tint_opacity * 100.0).round() as i32);
    ui.set_glass_tb_noise_intensity_pct((profile.noise_intensity * 100.0).round() as i32);
    ui.set_glass_tb_highlight_opacity_pct((profile.highlight_opacity * 100.0).round() as i32);
    ui.set_glass_start_enabled(cfg.shell_surfaces.start_menu);
    ui.set_glass_search_enabled(cfg.shell_surfaces.search);
    ui.set_glass_tray_overflow_enabled(cfg.shell_surfaces.tray_overflow);
}

fn read_glass_config_from_ui(ui: &SettingsWindow, base: &GlassConfig) -> GlassConfig {
    let mut cfg = base.clone();
    cfg.blur_radius = ui.get_glass_blur_radius() as f32;
    cfg.saturation = ui.get_glass_saturation_pct() as f32 / 100.0;
    cfg.corner_radius = ui.get_glass_corner_radius() as f32;
    cfg.noise_pattern = glass_ui::index_to_noise(ui.get_glass_noise_pattern());
    cfg.noise_intensity = ui.get_glass_noise_intensity_pct() as f32 / 100.0;
    cfg.highlight_enabled = ui.get_glass_highlight_enabled();
    cfg.highlight_opacity = ui.get_glass_highlight_opacity_pct() as f32 / 100.0;

    let tint_opacity = ui.get_glass_tint_opacity_pct() as f32 / 100.0;
    if ui.get_glass_tint_theme() == 1 {
        cfg.light_tint.opacity = tint_opacity;
    } else {
        cfg.dark_tint.opacity = tint_opacity;
    }

    cfg.taskbar.enabled = ui.get_glass_taskbar_enabled();
    cfg.taskbar.per_state_profiles = ui.get_glass_taskbar_per_state();
    cfg.taskbar.animation_ms = ui.get_glass_taskbar_animation_ms().max(0) as u32;
    let tb_idx = ui.get_glass_taskbar_state_tab();
    let profile = if cfg.taskbar.per_state_profiles {
        glass_ui::taskbar_profile_mut(&mut cfg, tb_idx)
    } else {
        &mut cfg.taskbar.normal
    };
    profile.blur_radius = ui.get_glass_tb_blur_radius() as f32;
    profile.tint_opacity = ui.get_glass_tb_tint_opacity_pct() as f32 / 100.0;
    profile.noise_intensity = ui.get_glass_tb_noise_intensity_pct() as f32 / 100.0;
    profile.highlight_opacity = ui.get_glass_tb_highlight_opacity_pct() as f32 / 100.0;
    cfg.shell_surfaces.start_menu = ui.get_glass_start_enabled();
    cfg.shell_surfaces.search = ui.get_glass_search_enabled();
    cfg.shell_surfaces.tray_overflow = ui.get_glass_tray_overflow_enabled();

    cfg.clamped()
}

fn refresh_folders_in_settings(
    ui: &SettingsWindow,
    registry: &FolderRegistry,
    search_query: &str,
    tag_filter: &str,
    item_type_filter: i32,
) {
    let q = search_query.trim().to_lowercase();
    let tf = tag_filter.trim();
    let mut entries = Vec::new();
    let total_items = registry.all().len() as i32;
    let total_folders = registry.all().iter().filter(|r| r.is_dir.unwrap_or(true)).count() as i32;
    let total_files = total_items - total_folders;

    for r in registry.all() {
        let is_dir = r.is_dir.unwrap_or(true);
        if item_type_filter == 1 && !is_dir {
            continue;
        }
        if item_type_filter == 2 && is_dir {
            continue;
        }

        let tags_display = r.display_tags();
        let path_str = r.path.to_string_lossy().to_string();

        if !tf.is_empty() && !r.effective_tags().iter().any(|t| t == tf) {
            continue;
        }
        if !q.is_empty()
            && !path_str.to_lowercase().contains(&q)
            && !tags_display.to_lowercase().contains(&q)
        {
            continue;
        }

        let size_text = r
            .cached_size_bytes
            .map(format_size_human)
            .unwrap_or_default();

        let date_str = if r.updated_at > 0 {
            format!("ID: {}", r.updated_at)
        } else {
            String::new()
        };

        let display_name = r
            .path
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(&path_str)
            .to_string();
        let parent_dir = r
            .path
            .parent()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_default();

        entries.push(FolderEntry {
            path: path_str.into(),
            display_name: display_name.into(),
            parent_dir: parent_dir.into(),
            tag: tags_display.into(),
            updated_at: date_str.into(),
            size_text: size_text.into(),
            is_dir,
        });
    }
    ui.set_total_items_count(total_items);
    ui.set_total_folders_count(total_folders);
    ui.set_total_files_count(total_files);
    ui.set_folders_list(ModelRc::new(VecModel::from(entries)));
}

fn refresh_tags_in_settings(ui: &SettingsWindow, store: &TagsStore, registry: &FolderRegistry) {
    let mut merged_tags: Vec<String> = store.tags().to_vec();
    for rec in registry.all() {
        for t in rec.effective_tags() {
            if !merged_tags.iter().any(|existing| existing == &t) {
                merged_tags.push(t);
            }
        }
    }
    let slint_strings: Vec<slint::SharedString> = merged_tags
        .iter()
        .map(|s| slint::SharedString::from(s.as_str()))
        .collect();
    ui.set_total_tags_count(slint_strings.len() as i32);
    ui.set_tags_list(ModelRc::new(VecModel::from(slint_strings)));

    let tag_items: Vec<TagEntryItem> = store
        .items()
        .iter()
        .map(|t| {
            let parsed = t.color_hex.as_deref().and_then(parse_hex_color);
            let usage_count = registry
                .all()
                .iter()
                .filter(|r| r.effective_tags().iter().any(|rt| rt == &t.name))
                .count() as i32;
            TagEntryItem {
                name: t.name.as_str().into(),
                color_hex: t.color_hex.clone().unwrap_or_default().into(),
                has_color: parsed.is_some(),
                tag_color: parsed
                    .map(|[r, g, b]| slint::Color::from_rgb_u8(r, g, b))
                    .unwrap_or_else(|| slint::Color::from_rgb_u8(139, 92, 246)),
                usage_count,
            }
        })
        .collect();
    ui.set_tag_entries(ModelRc::new(VecModel::from(tag_items)));
}

fn normalize_color_hex(raw: &str) -> Option<String> {
    let clean = raw.trim().trim_start_matches('#');
    if clean.len() == 6 && clean.chars().all(|c| c.is_ascii_hexdigit()) {
        Some(format!("#{}", clean.to_uppercase()))
    } else {
        None
    }
}

fn find_tray_icon_file() -> Option<PathBuf> {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            let candidate = parent
                .join("assets")
                .join("brand")
                .join("explorertags-tray.ico");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    let local = PathBuf::from("assets")
        .join("brand")
        .join("explorertags-tray.ico");
    if local.is_file() {
        return Some(local);
    }

    None
}

fn find_icons_directory() -> PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            let candidate = parent.join("Icons");
            if candidate.is_dir() {
                return candidate;
            }
        }
    }

    if let Ok(app_data) = std::env::var("APPDATA") {
        let candidate = PathBuf::from(app_data).join("ExplorerTags").join("Icons");
        if candidate.is_dir() {
            return candidate;
        }
    }

    PathBuf::from("Icons")
}

fn parse_hex_color(hex: &str) -> Option<[u8; 3]> {
    let clean = hex.trim().trim_start_matches('#');
    if clean.len() != 6 {
        return None;
    }
    let r = u8::from_str_radix(&clean[0..2], 16).ok()?;
    let g = u8::from_str_radix(&clean[2..4], 16).ok()?;
    let b = u8::from_str_radix(&clean[4..6], 16).ok()?;
    Some([r, g, b])
}

fn load_ico_as_slint_image(ico_path: &Path) -> Option<slint::Image> {
    if let Ok(img) = slint::Image::load_from_path(ico_path) {
        return Some(img);
    }
    let dyn_img = image::open(ico_path).ok()?;
    let rgba = dyn_img.into_rgba8();
    let (width, height) = rgba.dimensions();

    let buffer = SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(
        rgba.as_raw(),
        width,
        height,
    );

    Some(slint::Image::from_rgba8(buffer))
}

fn get_quicklook_hwnd() -> Option<HWND> {
    unsafe {
        if let Ok(hwnd) = FindWindowW(None, w!("ExplorerVision QuickLook")) {
            if !hwnd.0.is_null() {
                return Some(hwnd);
            }
        }
        None
    }
}

fn get_work_area_for_window(reference_hwnd: HWND) -> RECT {
    unsafe {
        let hmon = MonitorFromWindow(reference_hwnd, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(hmon, &mut mi).as_bool() {
            return mi.rcWork;
        }
        RECT {
            left: 0,
            top: 0,
            right: GetSystemMetrics(SM_CXSCREEN),
            bottom: GetSystemMetrics(SM_CYSCREEN),
        }
    }
}

fn calculate_adaptive_window_size(img_w: u32, img_h: u32, work_rect: RECT) -> (i32, i32) {
    let screen_w = (work_rect.right - work_rect.left).max(640);
    let screen_h = (work_rect.bottom - work_rect.top).max(480);

    let max_w = (screen_w * 75 / 100).min(1400);
    let max_h = (screen_h * 80 / 100).min(900);
    let header_h = QL_HEADER_HEIGHT_LOGICAL.round() as i32;
    let max_content_h = max_h - header_h;

    let aspect = img_w as f32 / img_h.max(1) as f32;

    let mut content_w = img_w as f32;
    let mut content_h = img_h as f32;

    if content_w > max_w as f32 {
        content_w = max_w as f32;
        content_h = content_w / aspect;
    }

    if content_h > max_content_h as f32 {
        content_h = max_content_h as f32;
        content_w = content_h * aspect;
    }

    let target_w = (content_w.round() as i32).max(580);
    let target_h = (content_h.round() as i32 + header_h).max(380);

    (target_w, target_h)
}

fn apply_window_styling_and_position(
    hwnd: HWND,
    width: i32,
    height: i32,
    work_rect: RECT,
    is_dark: bool,
) {
    unsafe {
        let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let _ = SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex_style | (WS_EX_NOACTIVATE.0 as isize));

        apply_studio_window_chrome(hwnd, is_dark, true);

        let dpi = GetDpiForWindow(hwnd);
        let scale = if dpi > 0 { dpi as f32 / 96.0 } else { 1.0 };
        let work_w = (work_rect.right - work_rect.left).max(400);
        let work_h = (work_rect.bottom - work_rect.top).max(320);

        let scaled_w = ((width as f32) * scale).round() as i32;
        let scaled_h = ((height as f32) * scale).round() as i32;
        let final_w = scaled_w.min((work_w * 92) / 100);
        let final_h = scaled_h.min((work_h * 92) / 100);

        let x = work_rect.left + (work_w - final_w) / 2;
        let y = work_rect.top + (work_h - final_h) / 2;

        let _ = SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            x,
            y,
            final_w,
            final_h,
            SWP_NOACTIVATE | SWP_FRAMECHANGED,
        );
    }
}

fn clamp_rect_to_work_area(rect: RECT, work: RECT) -> (i32, i32) {
    let w = (rect.right - rect.left).max(1);
    let h = (rect.bottom - rect.top).max(1);
    let max_x = (work.right - w).max(work.left);
    let max_y = (work.bottom - h).max(work.top);
    (rect.left.clamp(work.left, max_x), rect.top.clamp(work.top, max_y))
}

fn ensure_settings_window_visible_and_repainted(ui: &SettingsWindow, hwnd: HWND, is_dark: bool) {
    unsafe {
        let mut rect = RECT::default();
        if GetWindowRect(hwnd, &mut rect).is_ok() {
            let work = get_work_area_for_window(hwnd);
            let (new_x, new_y) = clamp_rect_to_work_area(rect, work);
            if new_x != rect.left || new_y != rect.top {
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    new_x,
                    new_y,
                    0,
                    0,
                    SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
        }
    }

    apply_studio_window_chrome(hwnd, is_dark, true);
    ui.window().request_redraw();

    unsafe {
        let _ = RedrawWindow(
            hwnd,
            None,
            None,
            RDW_INVALIDATE | RDW_UPDATENOW | RDW_ALLCHILDREN,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_clamp_rect_to_work_area_pulls_offscreen_window_back_inside() {
        let work = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1032,
        };
        let offscreen = RECT {
            left: 400,
            top: 700,
            right: 1180, // width 780
            bottom: 1280, // height 580 -> bottom 248px below taskbar
        };
        let (x, y) = clamp_rect_to_work_area(offscreen, work);
        assert_eq!(x, 400);
        assert_eq!(y, 1032 - 580);
    }
}
