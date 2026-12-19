#![windows_subsystem = "windows"]

slint::include_modules!();

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use explorer_tags_core::{
    apply_item_settings, apply_studio_window_chrome, detect_theme_with_accent,
    end_window_drag_resize_session, find_own_visible_window, find_own_window_by_title,
    get_item_state, get_or_create_styled_tinted_icon, hsv_to_rgb, is_drag_resize_session_active,
    minimize_window, parse_tag_list, remove_folder_color, remove_item_tags,
    render_tinted_preview_rgba, reset_item, rgb_to_hsv, start_window_drag_session,
    start_window_resize_session, update_window_drag_session, update_window_resize_session,
    CustomIconStyle, ResizeEdge, TagsStore,
};
use slint::{ComponentHandle, Model, ModelRc, SharedPixelBuffer, VecModel};

const BRAND_ICON_FILENAMES: &[&str] = &[
    "ExplorerVision Violet.ico",
    "ExplorerVision Indigo.ico",
    "ExplorerVision Lavender.ico",
    "ExplorerVision Magenta.ico",
    "ExplorerVision Cyan.ico",
    "ExplorerVision Emerald.ico",
];

fn read_configured_theme_and_accent() -> (String, String) {
    let cfg_path = TagsStore::app_data_dir().join("explorer_fx.json");
    if let Ok(content) = std::fs::read_to_string(cfg_path) {
        if let Ok(val) = serde_json::from_str::<serde_json::Value>(&content) {
            let mode = val
                .get("theme_mode")
                .and_then(|v| v.as_str())
                .unwrap_or("auto")
                .to_string();
            let accent = val
                .get("accent_preset")
                .and_then(|v| v.as_str())
                .unwrap_or("violet")
                .to_string();
            return (mode, accent);
        }
    }
    ("auto".to_string(), "violet".to_string())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    std::env::set_var("SLINT_BACKEND", "winit-software");
    let app = AppWindow::new()?;

    let (theme_mode, accent_preset) = read_configured_theme_and_accent();
    let theme = detect_theme_with_accent(&theme_mode, &accent_preset);
    app.set_dark_mode(theme.is_dark);
    app.set_accent_color(slint::Color::from_rgb_u8(
        theme.accent_rgb[0],
        theme.accent_rgb[1],
        theme.accent_rgb[2],
    ));

    // Применяем нативную DWM-хромировку сразу после создания HWND окна
    let chrome_is_dark = theme.is_dark;
    let chrome_timer = slint::Timer::default();
    chrome_timer.start(
        slint::TimerMode::SingleShot,
        std::time::Duration::from_millis(16),
        move || {
            if let Some(hwnd) = find_own_window_by_title("ExplorerVision").or_else(find_own_visible_window) {
                apply_studio_window_chrome(hwnd, chrome_is_dark, true);
            }
        },
    );

    let drag_pump_timer = Rc::new(slint::Timer::default());
    let start_pump = {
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
        let start_pump = start_pump.clone();
        app.on_window_drag_started(move || {
            if let Some(hwnd) = find_own_window_by_title("ExplorerVision").or_else(find_own_visible_window) {
                start_window_drag_session(hwnd);
                start_pump();
            }
        });
    }

    app.on_window_drag_moved(|| {
        update_window_drag_session();
    });

    {
        let timer_end = drag_pump_timer.clone();
        app.on_window_drag_ended(move || {
            timer_end.stop();
            end_window_drag_resize_session();
        });
    }

    {
        let start_pump = start_pump.clone();
        app.on_window_resize_started(move |edge_code| {
            if let Some(edge) = ResizeEdge::from_index(edge_code) {
                if let Some(hwnd) = find_own_window_by_title("ExplorerVision").or_else(find_own_visible_window) {
                    start_window_resize_session(hwnd, edge, 520, 460);
                    start_pump();
                }
            }
        });
    }

    app.on_window_resize_moved(|| {
        update_window_resize_session();
    });

    {
        let timer_end = drag_pump_timer.clone();
        app.on_window_resize_ended(move || {
            timer_end.stop();
            end_window_drag_resize_session();
        });
    }

    app.on_window_minimize(|| {
        if let Some(hwnd) = find_own_window_by_title("ExplorerVision").or_else(find_own_visible_window) {
            minimize_window(hwnd);
        }
    });

    // 1. Получаем пути переданных папок и файлов
    let target_folders: Vec<PathBuf> = std::env::args()
        .skip(1)
        .map(PathBuf::from)
        .filter(|p| p.is_dir() || p.is_file())
        .collect();

    // 2. Загружаем фирменные и классические иконки (единая сквозная индексация)
    let icons_dir = find_icons_directory();
    let (brand_icons, classic_icons) = load_brand_and_classic_icons(&icons_dir);
    let brand_count = brand_icons.len();

    let mut all_icons = Vec::with_capacity(brand_count + classic_icons.len());
    all_icons.extend(brand_icons.iter().cloned());
    all_icons.extend(classic_icons.iter().cloned());
    let loaded_icons_rc = Rc::new(all_icons);

    let mut brand_rows_vec: Vec<IconRow> = Vec::new();
    let mut cur_brand_row: Vec<IconData> = Vec::new();
    for (idx, (title, img, _)) in brand_icons.iter().enumerate() {
        cur_brand_row.push(IconData {
            id: idx as i32,
            title: title.clone().into(),
            image: img.clone(),
        });
        if cur_brand_row.len() == 3 {
            brand_rows_vec.push(IconRow {
                items: ModelRc::new(VecModel::from(std::mem::take(&mut cur_brand_row))),
            });
        }
    }
    if !cur_brand_row.is_empty() {
        brand_rows_vec.push(IconRow {
            items: ModelRc::new(VecModel::from(cur_brand_row)),
        });
    }
    app.set_brand_rows(ModelRc::new(VecModel::from(brand_rows_vec)));

    let classic_icons_rc = Rc::new(classic_icons);
    let initial_icon_rc = Rc::new(RefCell::new(None::<slint::Image>));

    let mut current_cols = 0;
    recompute_icon_rows(&app, &classic_icons_rc, brand_count, 520.0, &mut current_cols);

    // 3. Загружаем теги и состояние выделения
    let tags_store = Rc::new(RefCell::new(TagsStore::load()));
    let selected_tags_rc = Rc::new(RefCell::new(Vec::<String>::new()));

    let target_folders_rc = Rc::new(RefCell::new(target_folders));
    let icons_paths: Vec<String> = loaded_icons_rc.iter().map(|(_, _, p)| p.clone()).collect();
    let icons_paths_rc = Rc::new(icons_paths);
    let custom_icon_path_rc = Rc::new(RefCell::new(None::<PathBuf>));
    let user_picked_color_rc = Rc::new(RefCell::new(false));

    update_folder_header(
        &app,
        &target_folders_rc.borrow(),
        &tags_store.borrow(),
        &selected_tags_rc,
        &icons_paths_rc,
        &loaded_icons_rc,
        &initial_icon_rc,
        &custom_icon_path_rc,
        &user_picked_color_rc,
    );

    // 4. Адаптивная авто-подгонка сетки под ширину окна
    let resize_timer = slint::Timer::default();
    let timer_icons = classic_icons_rc.clone();
    let timer_store = tags_store.clone();
    let timer_sel_tags = selected_tags_rc.clone();
    let timer_app = app.as_weak();
    let mut tracked_cols = current_cols;
    let mut tracked_tag_width = 0.0f32;

    resize_timer.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(60), move || {
        if let Some(ui) = timer_app.upgrade() {
            let width = ui.get_visible_grid_width();
            if width > 120.0 {
                recompute_icon_rows(&ui, &timer_icons, brand_count, width, &mut tracked_cols);
                if (width - tracked_tag_width).abs() > 24.0 {
                    tracked_tag_width = width;
                    refresh_tag_chips_in_ui(&ui, &timer_store.borrow(), &timer_sel_tags.borrow(), width);
                }
            }
        }
    });

    // 5. Интерактивный предпросмотр и выбор цвета
    {
        let icon_sel_app = app.as_weak();
        let icon_sel_list = loaded_icons_rc.clone();
        let icon_sel_init = initial_icon_rc.clone();
        let custom_path_for_icon = custom_icon_path_rc.clone();
        let user_picked = user_picked_color_rc.clone();
        app.on_icon_selected(move |idx| {
            *custom_path_for_icon.borrow_mut() = None;
            *user_picked.borrow_mut() = idx >= 0;
            if let Some(ui) = icon_sel_app.upgrade() {
                ui.set_custom_color_active(false);
                if idx >= 0 && (idx as usize) < icon_sel_list.len() {
                    ui.set_preview_folder_icon(icon_sel_list[idx as usize].1.clone());
                } else if let Some(init_img) = icon_sel_init.borrow().as_ref() {
                    ui.set_preview_folder_icon(init_img.clone());
                }
            }
        });
    }

    {
        let last_preview_tick = Rc::new(RefCell::new(None::<std::time::Instant>));
        let hsv_app = app.as_weak();
        let custom_path_for_hsv = custom_icon_path_rc.clone();
        let user_picked = user_picked_color_rc.clone();
        app.on_hsv_changing(move |h, s, v| {
            let rgb = hsv_to_rgb(h, s, v);
            let hex = format!("{:02X}{:02X}{:02X}", rgb[0], rgb[1], rgb[2]);
            if let Some(ui) = hsv_app.upgrade() {
                sync_picker_ui(&ui, h, s, v, rgb, &hex);
            }
            let now = std::time::Instant::now();
            let should_render = last_preview_tick
                .borrow()
                .map(|t| now.duration_since(t).as_millis() >= 35)
                .unwrap_or(true);
            if should_render {
                *last_preview_tick.borrow_mut() = Some(now);
                apply_rgb_in_memory_preview(&hsv_app, &custom_path_for_hsv, &user_picked, rgb, true);
            }
        });
    }

    {
        let hsv_commit_app = app.as_weak();
        let custom_path_for_commit = custom_icon_path_rc.clone();
        let user_picked = user_picked_color_rc.clone();
        app.on_hsv_committed(move |h, s, v| {
            let rgb = hsv_to_rgb(h, s, v);
            let hex = format!("{:02X}{:02X}{:02X}", rgb[0], rgb[1], rgb[2]);
            if let Some(ui) = hsv_commit_app.upgrade() {
                sync_picker_ui(&ui, h, s, v, rgb, &hex);
            }
            apply_hex_color_preview(&hsv_commit_app, &custom_path_for_commit, &user_picked, &hex, true);
        });
    }

    {
        let hex_app = app.as_weak();
        let custom_path_for_hex = custom_icon_path_rc.clone();
        let user_picked = user_picked_color_rc.clone();
        app.on_hex_submitted(move |hex| {
            if let Some(rgb) = parse_hex_color(hex.as_str()) {
                let (h, s, v) = rgb_to_hsv(rgb[0], rgb[1], rgb[2]);
                let clean = format!("{:02X}{:02X}{:02X}", rgb[0], rgb[1], rgb[2]);
                if let Some(ui) = hex_app.upgrade() {
                    sync_picker_ui(&ui, h, s, v, rgb, &clean);
                }
                apply_hex_color_preview(&hex_app, &custom_path_for_hex, &user_picked, &clean, true);
            }
        });
    }

    {
        let style_app = app.as_weak();
        let custom_path_for_style = custom_icon_path_rc.clone();
        let user_picked = user_picked_color_rc.clone();
        app.on_custom_icon_style_changed(move |_style_idx| {
            let hex = style_app
                .upgrade()
                .map(|ui| ui.get_custom_color_hex().to_string())
                .unwrap_or_default();
            if !hex.trim().is_empty() {
                apply_hex_color_preview(&style_app, &custom_path_for_style, &user_picked, &hex, true);
            }
        });
    }

    // 6. Переключение чипсов мульти-тегов (+ авто-подстановка цвета тега по умолчанию)
    {
        let app_weak = app.as_weak();
        let store_rc = tags_store.clone();
        let sel_rc = selected_tags_rc.clone();
        let custom_path_rc = custom_icon_path_rc.clone();
        let user_picked_rc = user_picked_color_rc.clone();
        app.on_tag_toggled(move |tag_name| {
            let t = tag_name.to_string();
            let became_selected = {
                let mut sel = sel_rc.borrow_mut();
                if let Some(pos) = sel.iter().position(|x| x == &t) {
                    sel.remove(pos);
                    false
                } else {
                    sel.push(t.clone());
                    true
                }
            };

            if let Some(ui) = app_weak.upgrade() {
                let store = store_rc.borrow();
                let sel = sel_rc.borrow();
                let joined = sel.join("; ");
                ui.set_preview_tag_name(joined.into());
                ui.set_has_selected_tags(!sel.is_empty());
                let w = ui.get_visible_grid_width().max(540.0);
                refresh_tag_chips_in_ui(&ui, &store, &sel, w);

                // Если пользователь ещё не выбрал цвет вручную, применяем цвет тега по умолчанию (для папок)
                if !ui.get_file_only_mode()
                    && became_selected
                    && !*user_picked_rc.borrow()
                    && ui.get_selected_icon_index() < 0
                {
                    if let Some(hex) = store.color_for(&t) {
                        apply_hex_color_preview(&app_weak, &custom_path_rc, &user_picked_rc, hex, false);
                        let clean_hex = hex.trim_start_matches('#').to_uppercase();
                        ui.set_custom_color_hex(clean_hex.into());
                    }
                }
            }
        });
    }

    // Выбор папки через диалог при запуске без аргументов
    {
        let app_weak = app.as_weak();
        let folders_clone = target_folders_rc.clone();
        let store_clone = tags_store.clone();
        let sel_clone = selected_tags_rc.clone();
        let icons_paths_clone = icons_paths_rc.clone();
        let icons_clone = loaded_icons_rc.clone();
        let init_clone = initial_icon_rc.clone();
        let custom_clone = custom_icon_path_rc.clone();
        let picked_clone = user_picked_color_rc.clone();

        app.on_select_folder_clicked(move || {
            if let Some(folder) = rfd::FileDialog::new().pick_folder() {
                folders_clone.borrow_mut().clear();
                folders_clone.borrow_mut().push(folder);
                if let Some(ui) = app_weak.upgrade() {
                    update_folder_header(
                        &ui,
                        &folders_clone.borrow(),
                        &store_clone.borrow(),
                        &sel_clone,
                        &icons_paths_clone,
                        &icons_clone,
                        &init_clone,
                        &custom_clone,
                        &picked_clone,
                    );
                }
            }
        });
    }

    // Выбор файлов через диалог при запуске без аргументов
    {
        let app_weak = app.as_weak();
        let folders_clone = target_folders_rc.clone();
        let store_clone = tags_store.clone();
        let sel_clone = selected_tags_rc.clone();
        let icons_paths_clone = icons_paths_rc.clone();
        let icons_clone = loaded_icons_rc.clone();
        let init_clone = initial_icon_rc.clone();
        let custom_clone = custom_icon_path_rc.clone();
        let picked_clone = user_picked_color_rc.clone();

        app.on_select_file_clicked(move || {
            if let Some(files) = rfd::FileDialog::new().pick_files() {
                if !files.is_empty() {
                    folders_clone.borrow_mut().clear();
                    folders_clone.borrow_mut().extend(files);
                    if let Some(ui) = app_weak.upgrade() {
                        update_folder_header(
                            &ui,
                            &folders_clone.borrow(),
                            &store_clone.borrow(),
                            &sel_clone,
                            &icons_paths_clone,
                            &icons_clone,
                            &init_clone,
                            &custom_clone,
                            &picked_clone,
                        );
                    }
                }
            }
        });
    }

    // Применить выбранные цвет и мульти-теги
    {
        let app_weak = app.as_weak();
        let folders_clone = target_folders_rc.clone();
        let icons_paths_clone = icons_paths_rc.clone();
        let sel_clone = selected_tags_rc.clone();
        let custom_path_for_apply = custom_icon_path_rc.clone();

        app.on_apply_clicked(move |icon_idx| {
            let folders = folders_clone.borrow();
            if folders.is_empty() {
                if let Some(ui) = app_weak.upgrade() {
                    ui.hide().ok();
                }
                let _ = slint::quit_event_loop();
                return;
            }

            let custom_borrow = custom_path_for_apply.borrow();
            let mut icon_path_str: Option<String> = if let Some(p) = custom_borrow.as_ref() {
                Some(p.to_string_lossy().to_string())
            } else if icon_idx >= 0 && (icon_idx as usize) < icons_paths_clone.len() {
                Some(icons_paths_clone[icon_idx as usize].clone())
            } else {
                None
            };
            if icon_path_str.is_none() {
                if let Some(ui) = app_weak.upgrade() {
                    if ui.get_custom_color_active() {
                        if let Some(rgb) = parse_hex_color(ui.get_custom_color_hex().as_str()) {
                            let style = if ui.get_custom_icon_style() == 1 {
                                CustomIconStyle::BrandSymbol
                            } else {
                                CustomIconStyle::StandardFolder
                            };
                            if let Ok(p) = get_or_create_styled_tinted_icon(rgb, style) {
                                icon_path_str = Some(p.to_string_lossy().to_string());
                            }
                        }
                    }
                }
            }
            let icon_path = icon_path_str.as_deref();
            let tags = sel_clone.borrow().clone();
            let tags_arg = if folders.len() > 1 && tags.is_empty() {
                None
            } else {
                Some(tags.as_slice())
            };

            for f in folders.iter() {
                let _ = apply_item_settings(f, icon_path, tags_arg);
            }

            if let Some(ui) = app_weak.upgrade() {
                ui.hide().ok();
            }
            let _ = slint::quit_event_loop();
        });
    }

    // Снять только цвет
    {
        let app_weak = app.as_weak();
        let folders_clone = target_folders_rc.clone();
        app.on_remove_color_clicked(move || {
            for f in folders_clone.borrow().iter() {
                if f.is_dir() {
                    let _ = remove_folder_color(f);
                }
            }
            if let Some(ui) = app_weak.upgrade() {
                ui.hide().ok();
            }
            let _ = slint::quit_event_loop();
        });
    }

    // Снять только теги
    {
        let app_weak = app.as_weak();
        let folders_clone = target_folders_rc.clone();
        app.on_remove_tag_clicked(move || {
            for f in folders_clone.borrow().iter() {
                let _ = remove_item_tags(f);
            }
            if let Some(ui) = app_weak.upgrade() {
                ui.hide().ok();
            }
            let _ = slint::quit_event_loop();
        });
    }

    // Полный сброс
    {
        let app_weak = app.as_weak();
        let folders_clone = target_folders_rc.clone();
        app.on_reset_all_clicked(move || {
            for f in folders_clone.borrow().iter() {
                let _ = reset_item(f);
            }
            if let Some(ui) = app_weak.upgrade() {
                ui.hide().ok();
            }
            let _ = slint::quit_event_loop();
        });
    }

    {
        let app_weak = app.as_weak();
        app.on_cancel_clicked(move || {
            if let Some(ui) = app_weak.upgrade() {
                ui.hide().ok();
            }
            let _ = slint::quit_event_loop();
        });
    }

    // Добавление нового тега (с опциональным цветом по умолчанию)
    {
        let app_weak = app.as_weak();
        let store_rc = tags_store.clone();
        let sel_rc = selected_tags_rc.clone();
        let custom_path_rc = custom_icon_path_rc.clone();
        let user_picked_rc = user_picked_color_rc.clone();
        app.on_add_tag_confirmed(move |new_tag, color_hex| {
            let trimmed = new_tag.trim().to_string();
            let norm_color = normalize_color_hex(color_hex.as_str());
            let added = store_rc.borrow_mut().add_tag_with_color(&trimmed, norm_color.clone());
            if added {
                {
                    let mut sel = sel_rc.borrow_mut();
                    if !sel.contains(&trimmed) {
                        sel.push(trimmed.clone());
                    }
                }
                if let Some(ui) = app_weak.upgrade() {
                    let store = store_rc.borrow();
                    let sel = sel_rc.borrow();
                    ui.set_preview_tag_name(sel.join("; ").into());
                    ui.set_has_selected_tags(!sel.is_empty());
                    let w = ui.get_visible_grid_width().max(540.0);
                    refresh_tag_chips_in_ui(&ui, &store, &sel, w);

                    if !ui.get_file_only_mode() && !*user_picked_rc.borrow() && ui.get_selected_icon_index() < 0 {
                        if let Some(hex) = norm_color {
                            apply_hex_color_preview(&app_weak, &custom_path_rc, &user_picked_rc, &hex, false);
                            ui.set_custom_color_hex(hex.trim_start_matches('#').into());
                        }
                    }
                }
            }
        });
    }

    // Поиск тегов, изменение цвета тега и удаление из словаря
    {
        let app_weak = app.as_weak();
        let store_rc = tags_store.clone();
        let sel_rc = selected_tags_rc.clone();
        app.on_tag_search_changed(move |_q| {
            if let Some(ui) = app_weak.upgrade() {
                let w = ui.get_visible_grid_width().max(540.0);
                refresh_tag_chips_in_ui(&ui, &store_rc.borrow(), &sel_rc.borrow(), w);
            }
        });
    }

    {
        let app_weak = app.as_weak();
        let store_rc = tags_store.clone();
        let sel_rc = selected_tags_rc.clone();
        app.on_update_tag_color_clicked(move |tag_name, hex| {
            let norm = normalize_color_hex(hex.as_str());
            if store_rc.borrow_mut().set_tag_color(tag_name.as_str(), norm) {
                if let Some(ui) = app_weak.upgrade() {
                    let w = ui.get_visible_grid_width().max(540.0);
                    refresh_tag_chips_in_ui(&ui, &store_rc.borrow(), &sel_rc.borrow(), w);
                }
            }
        });
    }

    {
        let app_weak = app.as_weak();
        let store_rc = tags_store.clone();
        let sel_rc = selected_tags_rc.clone();
        app.on_delete_single_tag_clicked(move |tag_name| {
            let target = tag_name.to_string();
            if store_rc.borrow_mut().remove_tag(&target) {
                sel_rc.borrow_mut().retain(|t| t != &target);
                if let Some(ui) = app_weak.upgrade() {
                    let sel = sel_rc.borrow();
                    ui.set_preview_tag_name(sel.join("; ").into());
                    ui.set_has_selected_tags(!sel.is_empty());
                    let w = ui.get_visible_grid_width().max(540.0);
                    refresh_tag_chips_in_ui(&ui, &store_rc.borrow(), &sel, w);
                }
            }
        });
    }

    app.run()?;
    Ok(())
}

fn sync_picker_ui(ui: &AppWindow, h: f32, s: f32, v: f32, rgb: [u8; 3], hex_upper: &str) {
    let hue_rgb = hsv_to_rgb(h, 1.0, 1.0);
    ui.set_picker_hue(h);
    ui.set_picker_sat(s);
    ui.set_picker_val(v);
    ui.set_picker_hue_color(slint::Color::from_rgb_u8(hue_rgb[0], hue_rgb[1], hue_rgb[2]));
    ui.set_picker_current_color(slint::Color::from_rgb_u8(rgb[0], rgb[1], rgb[2]));
    ui.set_picker_rgb_r(rgb[0] as i32);
    ui.set_picker_rgb_g(rgb[1] as i32);
    ui.set_picker_rgb_b(rgb[2] as i32);
    ui.set_custom_color_hex(hex_upper.into());
}

fn apply_rgb_in_memory_preview(
    app_weak: &slint::Weak<AppWindow>,
    custom_path_rc: &Rc<RefCell<Option<PathBuf>>>,
    user_picked_rc: &Rc<RefCell<bool>>,
    rgb: [u8; 3],
    mark_user_picked: bool,
) {
    let style = app_weak
        .upgrade()
        .map(|ui| {
            if ui.get_custom_icon_style() == 1 {
                CustomIconStyle::BrandSymbol
            } else {
                CustomIconStyle::StandardFolder
            }
        })
        .unwrap_or(CustomIconStyle::StandardFolder);

    if let Ok((rgba, w, h)) = render_tinted_preview_rgba(rgb, style) {
        let buffer = SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(&rgba, w, h);
        let img = slint::Image::from_rgba8(buffer);
        if let Some(ui) = app_weak.upgrade() {
            ui.set_preview_folder_icon(img);
            ui.set_custom_color_active(true);
            ui.set_selected_icon_index(-1);
        }
        *custom_path_rc.borrow_mut() = None;
        if mark_user_picked {
            *user_picked_rc.borrow_mut() = true;
        }
    }
}

fn apply_hex_color_preview(
    app_weak: &slint::Weak<AppWindow>,
    custom_path_rc: &Rc<RefCell<Option<PathBuf>>>,
    user_picked_rc: &Rc<RefCell<bool>>,
    hex: &str,
    mark_user_picked: bool,
) {
    if let Some(rgb) = parse_hex_color(hex) {
        let (h, s, v) = rgb_to_hsv(rgb[0], rgb[1], rgb[2]);
        let clean = format!("{:02X}{:02X}{:02X}", rgb[0], rgb[1], rgb[2]);
        let style = app_weak
            .upgrade()
            .map(|ui| {
                sync_picker_ui(&ui, h, s, v, rgb, &clean);
                if ui.get_custom_icon_style() == 1 {
                    CustomIconStyle::BrandSymbol
                } else {
                    CustomIconStyle::StandardFolder
                }
            })
            .unwrap_or(CustomIconStyle::StandardFolder);
        if let Ok(icon_path) = get_or_create_styled_tinted_icon(rgb, style) {
            if let Some(img) = load_ico_as_slint_image(&icon_path) {
                if let Some(ui) = app_weak.upgrade() {
                    ui.set_preview_folder_icon(img);
                    ui.set_custom_color_active(true);
                    ui.set_selected_icon_index(-1);
                }
            }
            *custom_path_rc.borrow_mut() = Some(icon_path);
            if mark_user_picked {
                *user_picked_rc.borrow_mut() = true;
            }
        }
    }
}

fn recompute_icon_rows(
    app: &AppWindow,
    classic_icons: &[(String, slint::Image, String)],
    id_offset: usize,
    available_width: f32,
    current_cols: &mut usize,
) {
    let padding_and_scrollbar = 20.0 + 16.0;
    let inner_width = (available_width - padding_and_scrollbar).max(120.0);
    let spacing = 6.0;
    let target_slot = 136.0;
    let cols = ((inner_width + spacing) / target_slot).floor().clamp(2.0, 16.0) as usize;
    let card_w = ((inner_width - spacing * (cols - 1) as f32) / (cols as f32)).floor();

    app.set_card_width(card_w);

    if cols == *current_cols && app.get_icon_rows().row_count() > 0 {
        return;
    }
    *current_cols = cols;

    let mut rows: Vec<IconRow> = Vec::new();
    let mut current_row = Vec::new();

    for (idx, (title, img, _path)) in classic_icons.iter().enumerate() {
        current_row.push(IconData {
            id: (id_offset + idx) as i32,
            title: title.clone().into(),
            image: img.clone(),
        });

        if current_row.len() == cols {
            rows.push(IconRow {
                items: ModelRc::new(VecModel::from(std::mem::take(&mut current_row))),
            });
        }
    }
    if !current_row.is_empty() {
        rows.push(IconRow {
            items: ModelRc::new(VecModel::from(current_row)),
        });
    }

    app.set_icon_rows(ModelRc::new(VecModel::from(rows)));
}

fn refresh_tag_chips_in_ui(
    app: &AppWindow,
    store: &TagsStore,
    selected_tags: &[String],
    available_width: f32,
) {
    let query = app.get_tag_search_query().trim().to_lowercase();
    let max_row_w = (available_width - 24.0).max(240.0);
    let mut rows: Vec<TagChipRow> = Vec::new();
    let mut cur_row: Vec<TagChipItem> = Vec::new();
    let mut cur_w = 0.0f32;

    for item in store.items() {
        if !query.is_empty() && !item.name.to_lowercase().contains(&query) {
            continue;
        }
        let is_selected = selected_tags.iter().any(|s| s == &item.name);
        let parsed_color = item.color_hex.as_deref().and_then(parse_hex_color);
        let est_w = (item.name.chars().count() as f32 * 7.6) + 34.0 + if parsed_color.is_some() { 10.0 } else { 0.0 };

        if !cur_row.is_empty() && cur_w + est_w + 6.0 > max_row_w {
            rows.push(TagChipRow {
                items: ModelRc::new(VecModel::from(std::mem::take(&mut cur_row))),
            });
            cur_w = 0.0;
        }

        cur_w += est_w + 6.0;
        cur_row.push(TagChipItem {
            name: item.name.as_str().into(),
            has_color: parsed_color.is_some(),
            chip_color: parsed_color
                .map(|[r, g, b]| slint::Color::from_rgb_u8(r, g, b))
                .unwrap_or_else(|| slint::Color::from_rgb_u8(0, 120, 212)),
            selected: is_selected,
        });
    }

    if !cur_row.is_empty() {
        rows.push(TagChipRow {
            items: ModelRc::new(VecModel::from(cur_row)),
        });
    }

    app.set_tag_rows(ModelRc::new(VecModel::from(rows)));
}

#[allow(clippy::too_many_arguments)]
fn update_folder_header(
    app: &AppWindow,
    folders: &[PathBuf],
    store: &TagsStore,
    selected_tags_rc: &Rc<RefCell<Vec<String>>>,
    icons_paths: &[String],
    loaded_icons: &[(String, slint::Image, String)],
    initial_icon: &Rc<RefCell<Option<slint::Image>>>,
    custom_icon_path_rc: &Rc<RefCell<Option<PathBuf>>>,
    user_picked_color_rc: &Rc<RefCell<bool>>,
) {
    let fallback_icon = loaded_icons.first().map(|(_, img, _)| img.clone()).unwrap_or_default();
    *custom_icon_path_rc.borrow_mut() = None;
    *user_picked_color_rc.borrow_mut() = false;

    if folders.is_empty() {
        app.set_has_selection(false);
        app.set_file_only_mode(false);
        app.set_folder_name("Объект не выбран".into());
        app.set_folder_path_hint("Выберите папку или файл".into());
        app.set_folder_count(0);
        app.set_current_tag("".into());
        app.set_preview_tag_name("".into());
        app.set_has_selected_tags(false);
        selected_tags_rc.borrow_mut().clear();
        app.set_selected_icon_index(-1);
        app.set_preview_folder_icon(fallback_icon.clone());
        *initial_icon.borrow_mut() = Some(fallback_icon);
    } else {
        let has_dirs = folders.iter().any(|p| p.is_dir());
        app.set_has_selection(true);
        app.set_file_only_mode(!has_dirs);
        app.set_folder_count(folders.len() as i32);

        if folders.len() == 1 {
            let name = folders[0]
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("Объект");
            app.set_folder_name(name.into());
            let parent_hint = folders[0]
                .parent()
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_default();
            app.set_folder_path_hint(parent_hint.into());

            let state = get_item_state(&folders[0]);
            let current_tags = if !state.tags.is_empty() {
                state.tags.clone()
            } else if let Some(single) = &state.tag {
                parse_tag_list(single)
            } else {
                Vec::new()
            };

            let joined = current_tags.join("; ");
            *selected_tags_rc.borrow_mut() = current_tags.clone();
            app.set_current_tag(joined.clone().into());
            app.set_preview_tag_name(joined.into());
            app.set_has_selected_tags(!current_tags.is_empty());

            let mut resolved_icon = fallback_icon.clone();
            let mut matched_idx: i32 = -1;

            if let Some(icon_p) = state.icon_path {
                let norm = icon_p.trim_matches('"');
                let norm_path = PathBuf::from(norm);
                let norm_filename = norm_path
                    .file_name()
                    .and_then(|f| f.to_str())
                    .unwrap_or("");

                if let Some(pos) = icons_paths.iter().position(|p| {
                    p.eq_ignore_ascii_case(norm)
                        || (!norm_filename.is_empty()
                            && Path::new(p)
                                .file_name()
                                .and_then(|f| f.to_str())
                                .map(|f| f.eq_ignore_ascii_case(norm_filename))
                                .unwrap_or(false))
                }) {
                    matched_idx = pos as i32;
                    resolved_icon = loaded_icons[pos].1.clone();
                    *user_picked_color_rc.borrow_mut() = true;
                } else if norm_path.is_file() {
                    if let Some(img) = load_ico_as_slint_image(&norm_path) {
                        resolved_icon = img;
                        *custom_icon_path_rc.borrow_mut() = Some(norm_path);
                        *user_picked_color_rc.borrow_mut() = true;
                    }
                }
            }

            app.set_selected_icon_index(matched_idx);
            app.set_preview_folder_icon(resolved_icon.clone());
            *initial_icon.borrow_mut() = Some(resolved_icon);
        } else {
            let label = if !has_dirs {
                format!("Выделено файлов: {}", folders.len())
            } else {
                format!("Выделено объектов: {}", folders.len())
            };
            app.set_folder_name(label.into());
            app.set_folder_path_hint("Групповое применение".into());
            app.set_current_tag("".into());
            app.set_preview_tag_name("".into());
            app.set_has_selected_tags(false);
            selected_tags_rc.borrow_mut().clear();
            app.set_selected_icon_index(-1);
            app.set_preview_folder_icon(fallback_icon.clone());
            *initial_icon.borrow_mut() = Some(fallback_icon);
        }
    }

    let w = app.get_visible_grid_width().max(540.0);
    refresh_tag_chips_in_ui(app, store, &selected_tags_rc.borrow(), w);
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

    let local = PathBuf::from("Icons");
    if local.is_dir() {
        return local;
    }

    PathBuf::from("Icons")
}

fn load_brand_and_classic_icons(
    icons_dir: &Path,
) -> (
    Vec<(String, slint::Image, String)>,
    Vec<(String, slint::Image, String)>,
) {
    let mut brand_list = Vec::new();
    let brand_dir = icons_dir.join("Brand");
    if brand_dir.is_dir() {
        for filename in BRAND_ICON_FILENAMES {
            let file = brand_dir.join(filename);
            if file.is_file() {
                if let Some(img) = load_ico_as_slint_image(&file) {
                    let stem = file
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("ExplorerVision")
                        .replace("ExplorerVision ", "");
                    brand_list.push((stem, img, file.to_string_lossy().to_string()));
                }
            }
        }
    }

    let classic_list = load_all_icons(icons_dir);
    (brand_list, classic_list)
}

fn load_all_icons(icons_dir: &Path) -> Vec<(String, slint::Image, String)> {
    let mut list = Vec::new();
    if !icons_dir.is_dir() {
        return list;
    }

    let Ok(entries) = std::fs::read_dir(icons_dir) else {
        return list;
    };

    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.extension()
                .and_then(|e| e.to_str())
                .map(|ext| ext.eq_ignore_ascii_case("ico"))
                .unwrap_or(false)
        })
        .collect();

    files.sort();

    for file in files {
        let stem = file
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("Icon")
            .replace(" Folder", "");

        if let Some(img) = load_ico_as_slint_image(&file) {
            let full_path = file.to_string_lossy().to_string();
            list.push((stem, img, full_path));
        }
    }

    list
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

fn normalize_color_hex(raw: &str) -> Option<String> {
    let clean = raw.trim().trim_start_matches('#');
    if clean.len() == 6 && clean.chars().all(|c| c.is_ascii_hexdigit()) {
        Some(format!("#{}", clean.to_uppercase()))
    } else {
        None
    }
}
