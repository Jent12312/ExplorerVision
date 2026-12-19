pub mod cache;
pub mod html_views;
pub mod icons;
pub mod keyboard_hook;
pub mod markdown;
pub mod mouse_hook;
pub mod office;
pub mod office_export;
pub mod pagination;
pub mod pdf;
pub mod preview_host;
pub mod selection;
pub mod svg;
pub mod webview_host;
pub mod wic;
pub mod worker;

use std::fs;
use std::io::Read;
use std::os::windows::fs::MetadataExt;
use std::path::Path;

use explorer_tags_core::{
    calculate_folder_size, desktop_ini::decode_ini_bytes, detect_theme_with_accent,
    format_size_human,
    FolderRegistry, FolderSizeOptions,
};
use windows::core::HSTRING;
use windows::Win32::Foundation::SIZE;
use windows::Win32::Globalization::{
    MultiByteToWideChar, CP_ACP, CP_OEMCP, MB_ERR_INVALID_CHARS,
};
use windows::Win32::Graphics::Gdi::DeleteObject;
use windows::Win32::UI::Shell::{
    IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_THUMBNAILONLY,
};

use crate::explorer_fx;
use crate::folder_size_service::FolderSizeService;
use webview_host::{is_webview_available, WebViewContent};

const FILE_ATTRIBUTE_OFFLINE: u32 = 0x0000_1000;
const FILE_ATTRIBUTE_RECALL_ON_OPEN: u32 = 0x0004_0000;
const FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS: u32 = 0x0040_0000;
const MAX_TEXT_PREVIEW_BYTES: u64 = 256 * 1024;
const MAX_SVG_PREVIEW_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Clone, Debug)]
pub struct RawImageData {
    pub rgba: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub premultiplied: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DocBlockKind {
    Paragraph = 0,
    Heading1 = 1,
    Heading2 = 2,
    Heading3 = 3,
    ListItem = 4,
    Quote = 5,
    CodeBlock = 6,
    Divider = 7,
    TableRow = 8,
}

#[derive(Clone, Debug)]
pub struct DocBlockData {
    pub kind: DocBlockKind,
    pub text: String,
    pub prefix: String,
    pub indent_level: u8,
}

fn is_cloud_placeholder(path: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    let attrs = meta.file_attributes();
    (attrs
        & (FILE_ATTRIBUTE_OFFLINE
            | FILE_ATTRIBUTE_RECALL_ON_OPEN
            | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS))
        != 0
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewMode {
    Generic = 0,
    Image = 1,
    Code = 2,
    Zip = 3,
    Folder = 4,
    Pdf = 5,
    Media = 6,
    Document = 7,
    NativeHost = 8,
    WebView = 9,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaginationKind {
    None = 0,
    PdfWinRt = 1,
    Code = 2,
    Csv = 3,
    Xlsx = 4,
}

#[derive(Clone, Debug)]
pub struct ZipEntryData {
    pub name: String,
    pub size_formatted: String,
    pub is_dir: bool,
}

#[derive(Clone, Debug)]
pub struct HighlightSpanData {
    pub text: String,
    pub color_rgb: [u8; 3],
}

#[derive(Clone, Debug)]
pub struct HighlightLineData {
    pub line_number: usize,
    pub spans: Vec<HighlightSpanData>,
}

#[derive(Clone, Debug)]
pub struct FilePreviewData {
    pub file_name: String,
    pub file_path: String,
    pub file_size: String,
    pub metadata_badge: String,
    pub file_icon: String,
    pub file_icon_image: Option<RawImageData>,
    pub open_app_icon: Option<RawImageData>,
    pub view_mode: ViewMode,

    // Image / PDF / SVG
    pub image: Option<RawImageData>,
    pub image_width: u32,
    pub image_height: u32,
    pub has_transparency: bool,
    pub pdf_page_index: u32,
    pub pdf_page_count: u32,

    // Code / Text
    pub code_lines: Vec<HighlightLineData>,
    pub code_language: String,
    pub code_stats: String,

    // Formatted Document (Markdown / Office fallback / WebView2)
    pub doc_blocks: Vec<DocBlockData>,
    pub can_toggle_code: bool,
    pub toggle_preview_label: String,
    pub use_native_host: bool,
    pub webview_content: Option<WebViewContent>,
    pub alt_code_webview: Option<WebViewContent>,
    pub pagination_kind: PaginationKind,
    pub page_index: u32,
    pub page_count: u32,

    // Zip / Folder
    pub zip_entries: Vec<ZipEntryData>,
    pub zip_summary: String,

    // Folder
    pub folder_items_count: usize,
    pub folder_total_size: String,
    pub folder_tag: String,
    pub folder_details: String,

    // Media
    pub media_title: String,
    pub media_info: String,

    // Action button
    pub action_button_text: String,
}

pub fn make_generic_preview(
    file_name: String,
    file_path: String,
    file_size: String,
    metadata_badge: String,
    file_icon: String,
    folder_details: String,
    action_button_text: String,
) -> FilePreviewData {
    FilePreviewData {
        file_name,
        file_path,
        file_size,
        metadata_badge,
        file_icon,
        file_icon_image: None,
        open_app_icon: None,
        view_mode: ViewMode::Generic,
        image: None,
        image_width: 0,
        image_height: 0,
        has_transparency: false,
        pdf_page_index: 0,
        pdf_page_count: 0,
        code_lines: Vec::new(),
        code_language: String::new(),
        code_stats: String::new(),
        doc_blocks: Vec::new(),
        can_toggle_code: false,
        toggle_preview_label: "Превью".to_string(),
        use_native_host: false,
        webview_content: None,
        alt_code_webview: None,
        pagination_kind: PaginationKind::None,
        page_index: 0,
        page_count: 0,
        zip_entries: Vec::new(),
        zip_summary: String::new(),
        folder_items_count: 0,
        folder_total_size: String::new(),
        folder_tag: String::new(),
        folder_details,
        media_title: String::new(),
        media_info: String::new(),
        action_button_text,
    }
}

pub fn load_file_preview(path: &Path) -> FilePreviewData {
    load_file_preview_with_service(path, None)
}

pub fn load_file_preview_with_service(
    path: &Path,
    size_service: Option<&FolderSizeService>,
) -> FilePreviewData {
    let mut preview = load_file_preview_inner(path, size_service);
    attach_icons_and_tags(&mut preview, path);
    preview
}

pub fn load_pdf_page_preview(path: &Path, page_index: u32) -> Option<FilePreviewData> {
    let file_name = path
        .file_name()
        .and_then(|f| f.to_str())
        .unwrap_or("Документ.pdf")
        .to_string();
    let file_path = path.to_string_lossy().to_string();
    let file_size_bytes = fs::symlink_metadata(path).map(|m| m.len()).unwrap_or(0);
    let file_size = format_file_size(file_size_bytes);

    let rendered = pdf::render_pdf_page(path, page_index, 2000)?;
    let metadata_badge = format!("PDF / {} стр. / {}", rendered.page_count, file_size);

    let mut preview = make_visual_preview(
        file_name,
        file_path,
        file_size,
        metadata_badge,
        "📑",
        ViewMode::Pdf,
        rendered.image,
        rendered.width,
        rendered.height,
        "Открыть PDF",
    );
    preview.pdf_page_index = rendered.page_index;
    preview.pdf_page_count = rendered.page_count;
    preview.pagination_kind = PaginationKind::PdfWinRt;
    preview.page_index = rendered.page_index;
    preview.page_count = rendered.page_count;
    attach_icons_and_tags(&mut preview, path);
    Some(preview)
}

fn current_theme_colors() -> (bool, String) {
    let cfg = explorer_fx::get_config();
    let theme = detect_theme_with_accent(&cfg.theme_mode, &cfg.accent_preset);
    let [r, g, b] = theme.accent_rgb;
    (theme.is_dark, format!("#{r:02x}{g:02x}{b:02x}"))
}

pub fn load_text_page_preview(path: &Path, page_index: usize) -> Option<FilePreviewData> {
    let file_name = path
        .file_name()
        .and_then(|f| f.to_str())
        .unwrap_or("Файл")
        .to_string();
    let file_path = path.to_string_lossy().to_string();
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();
    let file_size_bytes = fs::symlink_metadata(path).map(|m| m.len()).unwrap_or(0);
    let file_size = format_file_size(file_size_bytes);

    let page = pagination::read_text_page(path, page_index, pagination::CODE_LINES_PER_PAGE)?;
    let lang = detect_language(&ext, &file_name);
    let cap_note = if page.truncated_at_cap {
        " (ограничено 32 МБ)"
    } else {
        ""
    };
    let code_stats = format!(
        "{} строк / {} / {}{}",
        page.total_lines, file_size, page.encoding_label, cap_note
    );
    let metadata_badge = format!("{lang} / {code_stats}");
    let code_lines = highlight_code_text_from_line(
        &page.text_slice,
        &ext,
        &file_name,
        pagination::CODE_LINES_PER_PAGE,
        page.start_line,
    );

    let (dark, accent_hex) = current_theme_colors();
    let webview_content = if is_webview_available() {
        Some(WebViewContent::Html {
            html: html_views::render_code_page_html(
                &code_lines,
                lang,
                &code_stats,
                page.page_index,
                page.page_count,
                dark,
                &accent_hex,
            ),
            virtual_folder: None,
        })
    } else {
        None
    };

    let mut preview = make_generic_preview(
        file_name.clone(),
        file_path,
        file_size,
        metadata_badge,
        get_code_icon(&ext, &file_name),
        String::new(),
        "Открыть".to_string(),
    );
    preview.view_mode = if webview_content.is_some() {
        ViewMode::WebView
    } else {
        ViewMode::Code
    };
    preview.webview_content = webview_content;
    preview.code_lines = code_lines;
    preview.code_language = lang.to_string();
    preview.code_stats = code_stats;
    preview.pagination_kind = PaginationKind::Code;
    preview.page_index = page.page_index as u32;
    preview.page_count = page.page_count as u32;
    attach_icons_and_tags(&mut preview, path);
    Some(preview)
}

pub fn load_csv_page_preview(path: &Path, page_index: usize) -> Option<FilePreviewData> {
    let file_name = path
        .file_name()
        .and_then(|f| f.to_str())
        .unwrap_or("Таблица.csv")
        .to_string();
    let file_path = path.to_string_lossy().to_string();
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("csv")
        .to_lowercase();
    let file_size_bytes = fs::symlink_metadata(path).map(|m| m.len()).unwrap_or(0);
    let file_size = format_file_size(file_size_bytes);

    let csv_page = pagination::read_csv_page(path, page_index, pagination::CSV_ROWS_PER_PAGE)?;
    let (dark, accent_hex) = current_theme_colors();
    let metadata_badge = format!(
        "{} / {} строк / {}",
        csv_page.delimiter_label, csv_page.total_rows, file_size
    );

    if is_webview_available() {
        let table_html = html_views::render_csv_page_html(&csv_page, dark, &accent_hex);
        let text_page = pagination::read_text_page(path, 0, pagination::CODE_LINES_PER_PAGE);
        let alt_code_webview = text_page.as_ref().map(|tp| {
            let lines = highlight_code_text_from_line(
                &tp.text_slice,
                &ext,
                &file_name,
                pagination::CODE_LINES_PER_PAGE,
                tp.start_line,
            );
            let stats = format!("{} строк / {} / {}", tp.total_lines, file_size, tp.encoding_label);
            WebViewContent::Html {
                html: html_views::render_code_page_html(
                    &lines,
                    "CSV",
                    &stats,
                    tp.page_index,
                    tp.page_count,
                    dark,
                    &accent_hex,
                ),
                virtual_folder: None,
            }
        });

        let mut preview = make_generic_preview(
            file_name,
            file_path,
            file_size,
            metadata_badge,
            "📊".to_string(),
            String::new(),
            "Открыть".to_string(),
        );
        preview.view_mode = ViewMode::WebView;
        preview.webview_content = Some(WebViewContent::Html {
            html: table_html,
            virtual_folder: None,
        });
        preview.alt_code_webview = alt_code_webview;
        preview.can_toggle_code = preview.alt_code_webview.is_some();
        preview.toggle_preview_label = "Таблица".to_string();
        preview.pagination_kind = PaginationKind::Csv;
        preview.page_index = csv_page.page_index as u32;
        preview.page_count = csv_page.page_count as u32;
        attach_icons_and_tags(&mut preview, path);
        return Some(preview);
    }

    load_text_page_preview(path, page_index)
}

pub fn load_xlsx_page_preview(path: &Path, page_index: usize) -> Option<FilePreviewData> {
    let file_name = path
        .file_name()
        .and_then(|f| f.to_str())
        .unwrap_or("Таблица.xlsx")
        .to_string();
    let file_path = path.to_string_lossy().to_string();
    let file_size_bytes = fs::symlink_metadata(path).map(|m| m.len()).unwrap_or(0);
    let file_size = format_file_size(file_size_bytes);

    let table_page = office::extract_xlsx_table_page(path, page_index, pagination::CSV_ROWS_PER_PAGE)?;
    let (dark, accent_hex) = current_theme_colors();
    let metadata_badge = format!("Excel / {} строк / {}", table_page.total_rows, file_size);

    if is_webview_available() {
        let html = html_views::render_csv_page_html(&table_page, dark, &accent_hex);
        let mut preview = make_generic_preview(
            file_name,
            file_path,
            file_size,
            metadata_badge,
            "📊".to_string(),
            String::new(),
            "Открыть в Excel".to_string(),
        );
        preview.view_mode = ViewMode::WebView;
        preview.webview_content = Some(WebViewContent::Html {
            html,
            virtual_folder: None,
        });
        preview.pagination_kind = PaginationKind::Xlsx;
        preview.page_index = table_page.page_index as u32;
        preview.page_count = table_page.page_count as u32;
        attach_icons_and_tags(&mut preview, path);
        return Some(preview);
    }

    None
}

pub fn load_presentation_text_preview(path: &Path, ext: &str) -> FilePreviewData {
    let file_name = path
        .file_name()
        .and_then(|f| f.to_str())
        .unwrap_or("Презентация")
        .to_string();
    let file_path = path.to_string_lossy().to_string();
    let file_size_bytes = fs::symlink_metadata(path).map(|m| m.len()).unwrap_or(0);
    let file_size = format_file_size(file_size_bytes);

    if let Some(mut doc) = office::load_office_fallback(path, ext) {
        let count_str = match doc.pages_or_slides {
            Some(n) => format!(" / {n} слайдов"),
            None => String::new(),
        };
        let metadata_badge = format!("PowerPoint{count_str} / {file_size}");
        doc.blocks.insert(
            0,
            DocBlockData {
                kind: DocBlockKind::Quote,
                text: "Предпросмотр презентаций в виде слайдов пока не поддерживается — показано текстовое содержимое".to_string(),
                prefix: String::new(),
                indent_level: 0,
            },
        );
        if is_webview_available() {
            let (dark, accent_hex) = current_theme_colors();
            let html = html_views::render_office_fallback_html(&doc.blocks, dark, &accent_hex);
            let mut p = make_generic_preview(
                file_name,
                file_path,
                file_size,
                metadata_badge,
                "📊".to_string(),
                String::new(),
                "Открыть в PowerPoint".to_string(),
            );
            p.view_mode = ViewMode::WebView;
            p.webview_content = Some(WebViewContent::Html {
                html,
                virtual_folder: None,
            });
            return p;
        }
        return make_document_preview(
            file_name,
            file_path,
            file_size,
            metadata_badge,
            "📊",
            doc.blocks,
            "Открыть в PowerPoint",
        );
    }

    make_generic_preview(
        file_name,
        file_path,
        file_size.clone(),
        format!("PowerPoint / {file_size}"),
        "📊".to_string(),
        "Предпросмотр презентаций PowerPoint пока не поддерживается — нажмите «Открыть» для просмотра в приложении".to_string(),
        "Открыть в PowerPoint".to_string(),
    )
}

pub fn load_office_fallback_preview(path: &Path) -> FilePreviewData {
    let file_name = path
        .file_name()
        .and_then(|f| f.to_str())
        .unwrap_or("Документ")
        .to_string();
    let file_path = path.to_string_lossy().to_string();
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();
    let file_size_bytes = fs::symlink_metadata(path).map(|m| m.len()).unwrap_or(0);
    let file_size = format_file_size(file_size_bytes);
    let (doc_label, open_label) = office_labels(&ext);

    if is_webview_available() {
        if let Some(pdf_path) = office_export::export_office_to_cached_pdf(path, &ext) {
            if let (Some(folder), Some(pdf_name)) = (
                pdf_path.parent(),
                pdf_path.file_name().and_then(|n| n.to_str()),
            ) {
                let encoded = html_views::encode_url_component(pdf_name);
                let mut preview = make_generic_preview(
                    file_name,
                    file_path,
                    file_size.clone(),
                    format!("{doc_label} / {file_size}"),
                    "📄".to_string(),
                    String::new(),
                    open_label.to_string(),
                );
                preview.view_mode = ViewMode::WebView;
                preview.webview_content = Some(WebViewContent::VirtualFileUrl {
                    folder: folder.to_path_buf(),
                    url_path: format!("https://ql-local.assets/{encoded}#toolbar=0&navpanes=0&view=FitH"),
                });
                attach_icons_and_tags(&mut preview, path);
                return preview;
            }
        }
    }

    let mut preview = if let Some(doc) = office::load_office_fallback(path, &ext) {
        let count_str = match (ext.as_str(), doc.pages_or_slides) {
            ("pptx" | "ppt", Some(n)) => format!(" / {n} слайдов"),
            (_, Some(n)) => format!(" / {n} стр."),
            _ => String::new(),
        };
        let metadata_badge = format!("{doc_label}{count_str} / {file_size}");
        if is_webview_available() {
            let (dark, accent_hex) = current_theme_colors();
            let html = html_views::render_office_fallback_html(&doc.blocks, dark, &accent_hex);
            let mut p = make_generic_preview(
                file_name,
                file_path,
                file_size,
                metadata_badge,
                "📄".to_string(),
                String::new(),
                open_label.to_string(),
            );
            p.view_mode = ViewMode::WebView;
            p.webview_content = Some(WebViewContent::Html {
                html,
                virtual_folder: None,
            });
            p
        } else {
            make_document_preview(
                file_name,
                file_path,
                file_size,
                metadata_badge,
                "📄",
                doc.blocks,
                open_label,
            )
        }
    } else {
        let metadata_badge = format!("{doc_label} / {file_size}");
        make_generic_preview(
            file_name,
            file_path,
            file_size.clone(),
            metadata_badge,
            "📄".to_string(),
            format!("Документ {doc_label} / {file_size}"),
            open_label.to_string(),
        )
    };

    attach_icons_and_tags(&mut preview, path);
    preview
}

fn attach_icons_and_tags(preview: &mut FilePreviewData, path: &Path) {
    let resolved = icons::resolve_icons_for_path(path);
    preview.file_icon_image = resolved.file_icon;
    preview.open_app_icon = resolved.open_app_icon;

    if preview.folder_tag.is_empty() {
        let tags = explorer_tags_core::read_item_tags(path);
        if !tags.is_empty() {
            preview.folder_tag = tags.join("; ");
        }
    }
}

fn office_labels(ext: &str) -> (&'static str, &'static str) {
    match ext {
        "ppt" | "pptx" => ("PowerPoint", "Открыть в PowerPoint"),
        "xls" | "xlsx" => ("Excel", "Открыть в Excel"),
        "odt" => ("ODT Документ", "Открыть документ"),
        "ods" => ("ODS Таблица", "Открыть таблицу"),
        "rtf" => ("RTF Документ", "Открыть документ"),
        _ => ("Word", "Открыть в Word"),
    }
}

fn load_file_preview_inner(
    path: &Path,
    size_service: Option<&FolderSizeService>,
) -> FilePreviewData {
    let file_name = path
        .file_name()
        .and_then(|f| f.to_str())
        .unwrap_or("Файл")
        .to_string();

    let file_path = path.to_string_lossy().to_string();

    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();

    // 1. Папки
    if path.is_dir() {
        return load_folder_preview(path, file_name, file_path, size_service);
    }

    let metadata = fs::symlink_metadata(path).ok();
    let file_size_bytes = metadata.as_ref().map(|m| m.len()).unwrap_or(0);
    let file_size = format_file_size(file_size_bytes);

    // Защита от облачных placeholder-файлов
    if is_cloud_placeholder(path) {
        return make_generic_preview(
            file_name,
            file_path,
            file_size.clone(),
            format!("Облачный файл / {file_size}"),
            "☁️".to_string(),
            "Файл хранится только в облаке и не загружен локально".to_string(),
            "Открыть файл".to_string(),
        );
    }

    // 2. ZIP архивы
    if ext == "zip" {
        if let Some(zip_preview) = load_zip_preview(path, &file_name, &file_path, &file_size) {
            return zip_preview;
        }
    }

    // 3. SVG (картинка через resvg + переключение на код)
    if ext == "svg" {
        if let Ok(file) = fs::File::open(path) {
            let mut bytes = Vec::new();
            if file.take(MAX_SVG_PREVIEW_BYTES).read_to_end(&mut bytes).is_ok() {
                let text_content = decode_ini_bytes(&bytes);
                let total_lines = text_content.lines().count().max(1);
                let code_lines = highlight_code_text(&text_content, "svg", &file_name, 300);
                let code_stats = format!("{total_lines} строк / {file_size}");

                if let Some(svg_res) = svg::render_svg_bytes(&bytes, 1600) {
                    let metadata_badge = format!(
                        "SVG / {} × {} px / {}",
                        svg_res.orig_width, svg_res.orig_height, file_size
                    );
                    let mut preview = make_visual_preview(
                        file_name,
                        file_path,
                        file_size,
                        metadata_badge,
                        "🖼️",
                        ViewMode::Image,
                        svg_res.image,
                        svg_res.orig_width,
                        svg_res.orig_height,
                        "Открыть",
                    );
                    preview.has_transparency = true;
                    preview.code_lines = code_lines;
                    preview.code_language = "SVG / XML".to_string();
                    preview.code_stats = code_stats;
                    preview.can_toggle_code = true;
                    preview.toggle_preview_label = "Картинка".to_string();
                    return preview;
                }

                // Невалидный SVG безопасно открываем как XML-код
                return FilePreviewData {
                    file_name,
                    file_path,
                    file_size,
                    metadata_badge: format!("SVG / {code_stats}"),
                    file_icon: "📄".to_string(),
                    file_icon_image: None,
                    open_app_icon: None,
                    view_mode: ViewMode::Code,
                    image: None,
                    image_width: 0,
                    image_height: 0,
                    has_transparency: false,
                    pdf_page_index: 0,
                    pdf_page_count: 0,
                    code_lines,
                    code_language: "SVG / XML".to_string(),
                    code_stats,
                    doc_blocks: Vec::new(),
                    can_toggle_code: false,
                    toggle_preview_label: "Картинка".to_string(),
                    use_native_host: false,
                    webview_content: None,
                    alt_code_webview: None,
                    pagination_kind: PaginationKind::None,
                    page_index: 0,
                    page_count: 0,
                    zip_entries: Vec::new(),
                    zip_summary: String::new(),
                    folder_items_count: 0,
                    folder_total_size: String::new(),
                    folder_tag: String::new(),
                    folder_details: String::new(),
                    media_title: String::new(),
                    media_info: String::new(),
                    action_button_text: "Открыть".to_string(),
                };
            }
        }
    }

    // 4. Растровые изображения (быстрый качественный фильтр CatmullRom)
    let is_img = matches!(
        ext.as_str(),
        "png" | "jpg" | "jpeg" | "webp" | "bmp" | "ico" | "gif"
    );

    if is_img {
        if let Ok(dyn_img) = image::open(path) {
            let (orig_w, orig_h) = (dyn_img.width(), dyn_img.height());
            let has_alpha = dyn_img.color().has_alpha();

            // SAFETY: GetSystemMetrics безопасен без аргументов-указателей.
            let screen_w = unsafe {
                windows::Win32::UI::WindowsAndMessaging::GetSystemMetrics(
                    windows::Win32::UI::WindowsAndMessaging::SM_CXSCREEN,
                )
            } as u32;
            // SAFETY: GetSystemMetrics безопасен без аргументов-указателей.
            let screen_h = unsafe {
                windows::Win32::UI::WindowsAndMessaging::GetSystemMetrics(
                    windows::Win32::UI::WindowsAndMessaging::SM_CYSCREEN,
                )
            } as u32;

            let max_vw = (screen_w * 75 / 100).clamp(600, 1600);
            let max_vh = (screen_h * 80 / 100).clamp(400, 960);

            let (w, h, rgba_bytes) = if orig_w > max_vw || orig_h > max_vh {
                let aspect = orig_w as f32 / orig_h.max(1) as f32;
                let (target_w, target_h) = if (max_vw as f32 / aspect) <= max_vh as f32 {
                    (max_vw, ((max_vw as f32 / aspect).round() as u32).max(1))
                } else {
                    (((max_vh as f32 * aspect).round() as u32).max(1), max_vh)
                };

                let res = image::imageops::resize(
                    &dyn_img.to_rgba8(),
                    target_w,
                    target_h,
                    image::imageops::FilterType::CatmullRom,
                );
                (target_w, target_h, res.into_raw())
            } else {
                (orig_w, orig_h, dyn_img.into_rgba8().into_raw())
            };

            let metadata_badge =
                format!("{} / {} × {} px / {}", ext.to_uppercase(), orig_w, orig_h, file_size);

            let mut preview = make_visual_preview(
                file_name,
                file_path,
                file_size,
                metadata_badge,
                "🖼️",
                ViewMode::Image,
                RawImageData {
                    rgba: rgba_bytes,
                    width: w,
                    height: h,
                    premultiplied: false,
                },
                orig_w,
                orig_h,
                "Открыть",
            );
            preview.has_transparency = has_alpha;
            return preview;
        }
    }

    // 4.1 Дополнительные форматы изображений через Windows WIC (HEIC, AVIF, TIFF, RAW, DDS, JXR)
    if wic::is_wic_extra_image_ext(&ext) {
        // SAFETY: GetSystemMetrics has no pointer arguments.
        let screen_w = unsafe {
            windows::Win32::UI::WindowsAndMessaging::GetSystemMetrics(
                windows::Win32::UI::WindowsAndMessaging::SM_CXSCREEN,
            )
        } as u32;
        // SAFETY: GetSystemMetrics has no pointer arguments.
        let screen_h = unsafe {
            windows::Win32::UI::WindowsAndMessaging::GetSystemMetrics(
                windows::Win32::UI::WindowsAndMessaging::SM_CYSCREEN,
            )
        } as u32;
        let max_vw = (screen_w * 75 / 100).clamp(600, 1600);
        let max_vh = (screen_h * 80 / 100).clamp(400, 960);

        if let Some((img_raw, orig_w, orig_h, has_alpha)) =
            wic::decode_image_via_wic(path, max_vw, max_vh)
        {
            let metadata_badge =
                format!("{} / {} × {} px / {}", ext.to_uppercase(), orig_w, orig_h, file_size);
            let mut preview = make_visual_preview(
                file_name,
                file_path,
                file_size,
                metadata_badge,
                "🖼️",
                ViewMode::Image,
                img_raw,
                orig_w,
                orig_h,
                "Открыть",
            );
            preview.has_transparency = has_alpha;
            return preview;
        }
    }

    // 5. Markdown (.md, .markdown) — WebView2 GitHub Markdown + переключение на код (с фоллбэком в Slint)
    if ext == "md" || ext == "markdown" {
        if let Ok(file) = fs::File::open(path) {
            let mut bytes = Vec::new();
            if file.take(MAX_TEXT_PREVIEW_BYTES).read_to_end(&mut bytes).is_ok() {
                let text_content = decode_ini_bytes(&bytes);
                let total_lines = text_content.lines().count().max(1);
                let code_stats = format!("{total_lines} строк / {file_size}");
                let metadata_badge = format!("Markdown / {code_stats}");
                let code_lines = highlight_code_text(&text_content, &ext, &file_name, 500);

                if is_webview_available() {
                    let (dark, accent_hex) = current_theme_colors();
                    let md_html = html_views::render_markdown_html(&text_content, dark, &accent_hex);
                    let code_html = html_views::render_code_page_html(
                        &code_lines,
                        "Markdown",
                        &code_stats,
                        0,
                        1,
                        dark,
                        &accent_hex,
                    );
                    let mut preview = make_generic_preview(
                        file_name,
                        file_path,
                        file_size,
                        metadata_badge,
                        "📝".to_string(),
                        String::new(),
                        "Открыть".to_string(),
                    );
                    preview.view_mode = ViewMode::WebView;
                    preview.webview_content = Some(WebViewContent::Html {
                        html: md_html,
                        virtual_folder: path.parent().map(|p| p.to_path_buf()),
                    });
                    preview.alt_code_webview = Some(WebViewContent::Html {
                        html: code_html,
                        virtual_folder: None,
                    });
                    preview.code_lines = code_lines;
                    preview.code_language = "Markdown".to_string();
                    preview.code_stats = code_stats;
                    preview.can_toggle_code = true;
                    preview.toggle_preview_label = "Превью".to_string();
                    return preview;
                }

                let doc_blocks = markdown::parse_markdown_blocks(&text_content, 600);
                let mut preview = make_document_preview(
                    file_name,
                    file_path,
                    file_size,
                    metadata_badge,
                    "📝",
                    doc_blocks,
                    "Открыть",
                );
                preview.code_lines = code_lines;
                preview.code_language = "Markdown".to_string();
                preview.code_stats = code_stats;
                preview.can_toggle_code = true;
                preview.toggle_preview_label = "Превью".to_string();
                return preview;
            }
        }
    }

    // 5.1 CSV / TSV таблицы — пагинированная виртуальная таблица (200 строк/стр.)
    if matches!(ext.as_str(), "csv" | "tsv") {
        if let Some(csv_preview) = load_csv_page_preview(path, 0) {
            return csv_preview;
        }
    }

    // 5.2 3D-модели (.obj, .stl, .glb) — встроенный WebGL2 вьюер в WebView2
    if matches!(ext.as_str(), "obj" | "stl" | "glb") && is_webview_available() {
        if let (Some(folder), Some(fname)) = (
            path.parent(),
            path.file_name().and_then(|n| n.to_str()),
        ) {
            let (dark, accent_hex) = current_theme_colors();
            let encoded = html_views::encode_url_component(fname);
            let viewer_html = html_views::render_3d_viewer_html(&encoded, &ext, dark, &accent_hex);
            let mut preview = make_generic_preview(
                file_name,
                file_path,
                file_size.clone(),
                format!("3D {} / {}", ext.to_uppercase(), file_size),
                "🧊".to_string(),
                String::new(),
                "Открыть".to_string(),
            );
            preview.view_mode = ViewMode::WebView;
            preview.webview_content = Some(WebViewContent::Html {
                html: viewer_html,
                virtual_folder: Some(folder.to_path_buf()),
            });
            return preview;
        }
    }

    // 6. Текстовые файлы, конфиги, код и dotfiles (пагинация по 500 строк)
    let is_known_binary = matches!(
        ext.as_str(),
        "pdf" | "zip" | "rar" | "7z" | "tar" | "gz" | "docx" | "doc" | "pptx" | "ppt"
            | "xlsx" | "xls" | "odt" | "ods" | "odp" | "rtf" | "mp3" | "wav" | "flac" | "aac"
            | "m4a" | "ogg" | "wma" | "mp4" | "mkv" | "avi" | "mov" | "webm" | "wmv"
            | "flv" | "exe" | "dll" | "bin" | "pdb" | "iso" | "msi" | "obj" | "stl" | "glb"
            | "gltf"
    );

    if !is_img && !wic::is_wic_extra_image_ext(&ext) && !is_known_binary {
        if let Some(text_preview) = load_text_page_preview(path, 0) {
            return text_preview;
        }
    }

    // 7. PDF Документы (нативный Chromium PDF в WebView2 -> фоллбэк WinRT PDF)
    if ext == "pdf" {
        if is_webview_available() {
            if let (Some(folder), Some(fname)) = (
                path.parent(),
                path.file_name().and_then(|n| n.to_str()),
            ) {
                let encoded = html_views::encode_url_component(fname);
                let mut preview = make_generic_preview(
                    file_name,
                    file_path,
                    file_size.clone(),
                    format!("PDF / {file_size}"),
                    "📑".to_string(),
                    String::new(),
                    "Открыть PDF".to_string(),
                );
                preview.view_mode = ViewMode::WebView;
                preview.webview_content = Some(WebViewContent::VirtualFileUrl {
                    folder: folder.to_path_buf(),
                    url_path: format!("https://ql-local.assets/{encoded}#toolbar=0&navpanes=0&view=FitH"),
                });
                return preview;
            }
        }

        if let Some(rendered) = pdf::render_pdf_page(path, 0, 2000) {
            let metadata_badge = format!("PDF / {} стр. / {}", rendered.page_count, file_size);
            let mut preview = make_visual_preview(
                file_name,
                file_path,
                file_size,
                metadata_badge,
                "📑",
                ViewMode::Pdf,
                rendered.image,
                rendered.width,
                rendered.height,
                "Открыть PDF",
            );
            preview.pdf_page_index = rendered.page_index;
            preview.pdf_page_count = rendered.page_count;
            preview.pagination_kind = PaginationKind::PdfWinRt;
            preview.page_index = rendered.page_index;
            preview.page_count = rendered.page_count;
            return preview;
        }

        let metadata_badge = format!("PDF / {file_size}");
        if let Some(pdf_img) = extract_shell_thumbnail(path, 1600) {
            let (w, h) = (pdf_img.width, pdf_img.height);
            return make_visual_preview(
                file_name,
                file_path,
                file_size,
                metadata_badge,
                "📑",
                ViewMode::Pdf,
                pdf_img,
                w,
                h,
                "Открыть PDF",
            );
        }

        return make_generic_preview(
            file_name,
            file_path,
            file_size.clone(),
            metadata_badge,
            "📑".to_string(),
            format!("Документ PDF / {file_size}"),
            "Открыть PDF".to_string(),
        );
    }

    // 8. Офисные документы
    // Презентации (.ppt/.pptx): мгновенный текстовый режим с уведомлением без COM/PreviewHost задержек
    if matches!(ext.as_str(), "ppt" | "pptx") {
        return load_presentation_text_preview(path, &ext);
    }

    // Таблицы Excel (.xlsx): мгновенная пагинированная таблица в WebView2; .xls: быстрая карточка
    if ext == "xlsx" {
        if let Some(xlsx_preview) = load_xlsx_page_preview(path, 0) {
            return xlsx_preview;
        }
        return load_office_fallback_preview(path);
    }
    if ext == "xls" {
        return make_generic_preview(
            file_name,
            file_path,
            file_size.clone(),
            format!("Excel / {file_size}"),
            "📊".to_string(),
            format!("Таблица Excel (.xls) / {file_size}"),
            "Открыть в Excel".to_string(),
        );
    }

    // Word / RTF (.doc, .docx, .rtf): нативный IPreviewHandler -> COM PDF -> HTML fallback
    if matches!(ext.as_str(), "doc" | "docx" | "rtf") {
        let (doc_label, open_label) = office_labels(&ext);
        if preview_host::has_office_preview_handler(&ext) {
            let metadata_badge = format!("{doc_label} / {file_size}");
            return FilePreviewData {
                file_name,
                file_path,
                file_size,
                metadata_badge,
                file_icon: "📄".to_string(),
                file_icon_image: None,
                open_app_icon: None,
                view_mode: ViewMode::NativeHost,
                image: None,
                image_width: 0,
                image_height: 0,
                has_transparency: false,
                pdf_page_index: 0,
                pdf_page_count: 0,
                code_lines: Vec::new(),
                code_language: String::new(),
                code_stats: String::new(),
                doc_blocks: Vec::new(),
                can_toggle_code: false,
                toggle_preview_label: "Превью".to_string(),
                use_native_host: true,
                webview_content: None,
                alt_code_webview: None,
                pagination_kind: PaginationKind::None,
                page_index: 0,
                page_count: 0,
                zip_entries: Vec::new(),
                zip_summary: String::new(),
                folder_items_count: 0,
                folder_total_size: String::new(),
                folder_tag: String::new(),
                folder_details: String::new(),
                media_title: String::new(),
                media_info: String::new(),
                action_button_text: open_label.to_string(),
            };
        }

        return load_office_fallback_preview(path);
    }

    // 9. OpenDocument (.odt, .ods)
    if matches!(ext.as_str(), "odt" | "ods") {
        return load_office_fallback_preview(path);
    }

    // 10. Аудио и Видео (HTML5 плеер в WebView2 -> карточка фоллбэк)
    let is_audio = matches!(
        ext.as_str(),
        "mp3" | "wav" | "flac" | "aac" | "m4a" | "ogg" | "wma"
    );
    let is_video = matches!(
        ext.as_str(),
        "mp4" | "mkv" | "avi" | "mov" | "webm" | "wmv" | "flv" | "m4v"
    );

    if is_audio || is_video {
        let can_html5 = matches!(
            ext.as_str(),
            "mp4" | "webm" | "m4v" | "mov" | "mp3" | "wav" | "ogg" | "m4a" | "flac"
        );
        let metadata_badge = format!("{} / {}", ext.to_uppercase(), file_size);
        let media_info = format!("Формат .{} / Размер {}", ext.to_uppercase(), file_size);

        if can_html5 && is_webview_available() {
            if let (Some(folder), Some(fname)) = (
                path.parent(),
                path.file_name().and_then(|n| n.to_str()),
            ) {
                let (dark, accent_hex) = current_theme_colors();
                let encoded = html_views::encode_url_component(fname);
                let player_html = html_views::render_media_html(
                    &encoded,
                    is_video,
                    &file_name,
                    &media_info,
                    dark,
                    &accent_hex,
                );
                let mut preview = make_generic_preview(
                    file_name.clone(),
                    file_path,
                    file_size,
                    metadata_badge,
                    if is_audio { "🎵" } else { "🎬" }.to_string(),
                    String::new(),
                    "Воспроизвести".to_string(),
                );
                preview.view_mode = ViewMode::WebView;
                preview.webview_content = Some(WebViewContent::Html {
                    html: player_html,
                    virtual_folder: Some(folder.to_path_buf()),
                });
                preview.media_title = file_name;
                preview.media_info = media_info;
                return preview;
            }
        }

        let thumb = if is_video {
            extract_shell_thumbnail(path, 1000)
        } else {
            None
        };
        let (w, h) = thumb.as_ref().map(|t| (t.width, t.height)).unwrap_or((0, 0));

        return FilePreviewData {
            file_name: file_name.clone(),
            file_path,
            file_size,
            metadata_badge,
            file_icon: if is_audio {
                "🎵".to_string()
            } else {
                "🎬".to_string()
            },
            file_icon_image: None,
            open_app_icon: None,
            view_mode: if thumb.is_some() && is_video {
                ViewMode::Image
            } else {
                ViewMode::Media
            },
            image: thumb,
            image_width: w,
            image_height: h,
            has_transparency: false,
            pdf_page_index: 0,
            pdf_page_count: 0,
            code_lines: Vec::new(),
            code_language: String::new(),
            code_stats: String::new(),
            doc_blocks: Vec::new(),
            can_toggle_code: false,
            toggle_preview_label: "Превью".to_string(),
            use_native_host: false,
            webview_content: None,
            alt_code_webview: None,
            pagination_kind: PaginationKind::None,
            page_index: 0,
            page_count: 0,
            zip_entries: Vec::new(),
            zip_summary: String::new(),
            folder_items_count: 0,
            folder_total_size: String::new(),
            folder_tag: String::new(),
            folder_details: String::new(),
            media_title: file_name,
            media_info,
            action_button_text: "Воспроизвести".to_string(),
        };
    }

    // 11. Настоящий Thumbnail для других типов файлов
    if let Some(thumb) = extract_shell_thumbnail(path, 800) {
        let (w, h) = (thumb.width, thumb.height);
        let metadata_badge = format!("{} / {}", ext.to_uppercase(), file_size);
        return make_visual_preview(
            file_name,
            file_path,
            file_size,
            metadata_badge,
            "📄",
            ViewMode::Image,
            thumb,
            w,
            h,
            "Открыть",
        );
    }

    // 12. Общий fallback
    let ext_label = if ext.is_empty() {
        "Файл".to_string()
    } else {
        ext.to_uppercase()
    };
    let metadata_badge = format!("{ext_label} / {file_size}");
    make_generic_preview(
        file_name,
        file_path,
        file_size.clone(),
        metadata_badge,
        "📄".to_string(),
        format!(
            "Файл {} / {}",
            if ext.is_empty() {
                "без расширения".to_string()
            } else {
                ext.to_uppercase()
            },
            file_size
        ),
        "Открыть файл".to_string(),
    )
}

fn make_visual_preview(
    file_name: String,
    file_path: String,
    file_size: String,
    metadata_badge: String,
    file_icon: &str,
    view_mode: ViewMode,
    image: RawImageData,
    image_width: u32,
    image_height: u32,
    action_button_text: &str,
) -> FilePreviewData {
    FilePreviewData {
        file_name,
        file_path,
        file_size,
        metadata_badge,
        file_icon: file_icon.to_string(),
        file_icon_image: None,
        open_app_icon: None,
        view_mode,
        image: Some(image),
        image_width,
        image_height,
        has_transparency: false,
        pdf_page_index: 0,
        pdf_page_count: 0,
        code_lines: Vec::new(),
        code_language: String::new(),
        code_stats: String::new(),
        doc_blocks: Vec::new(),
        can_toggle_code: false,
        toggle_preview_label: "Превью".to_string(),
        use_native_host: false,
        webview_content: None,
        alt_code_webview: None,
        pagination_kind: PaginationKind::None,
        page_index: 0,
        page_count: 0,
        zip_entries: Vec::new(),
        zip_summary: String::new(),
        folder_items_count: 0,
        folder_total_size: String::new(),
        folder_tag: String::new(),
        folder_details: String::new(),
        media_title: String::new(),
        media_info: String::new(),
        action_button_text: action_button_text.to_string(),
    }
}

fn make_document_preview(
    file_name: String,
    file_path: String,
    file_size: String,
    metadata_badge: String,
    file_icon: &str,
    doc_blocks: Vec<DocBlockData>,
    action_button_text: &str,
) -> FilePreviewData {
    FilePreviewData {
        file_name,
        file_path,
        file_size,
        metadata_badge,
        file_icon: file_icon.to_string(),
        file_icon_image: None,
        open_app_icon: None,
        view_mode: ViewMode::Document,
        image: None,
        image_width: 0,
        image_height: 0,
        has_transparency: false,
        pdf_page_index: 0,
        pdf_page_count: 0,
        code_lines: Vec::new(),
        code_language: String::new(),
        code_stats: String::new(),
        doc_blocks,
        can_toggle_code: false,
        toggle_preview_label: "Превью".to_string(),
        use_native_host: false,
        webview_content: None,
        alt_code_webview: None,
        pagination_kind: PaginationKind::None,
        page_index: 0,
        page_count: 0,
        zip_entries: Vec::new(),
        zip_summary: String::new(),
        folder_items_count: 0,
        folder_total_size: String::new(),
        folder_tag: String::new(),
        folder_details: String::new(),
        media_title: String::new(),
        media_info: String::new(),
        action_button_text: action_button_text.to_string(),
    }
}

// -------------------------------------------------------------
// Подсветка синтаксиса кода (с слиянием соседних спанов — P4)
// -------------------------------------------------------------
pub fn highlight_code_text(
    text: &str,
    ext: &str,
    file_name: &str,
    max_lines: usize,
) -> Vec<HighlightLineData> {
    highlight_code_text_from_line(text, ext, file_name, max_lines, 1)
}

pub fn highlight_code_text_from_line(
    text: &str,
    ext: &str,
    file_name: &str,
    max_lines: usize,
    start_line: usize,
) -> Vec<HighlightLineData> {
    let mut lines = Vec::new();
    let keywords = get_keywords_for_ext(ext, file_name);
    let base = start_line.max(1);

    for (idx, line) in text.lines().take(max_lines).enumerate() {
        let line_num = base + idx;
        let spans = coalesce_spans(tokenize_line(line, ext, file_name, keywords));
        lines.push(HighlightLineData {
            line_number: line_num,
            spans,
        });
    }

    lines
}

fn coalesce_spans(spans: Vec<HighlightSpanData>) -> Vec<HighlightSpanData> {
    let mut merged: Vec<HighlightSpanData> = Vec::with_capacity(spans.len());
    for span in spans {
        if let Some(last) = merged.last_mut() {
            if last.color_rgb == span.color_rgb {
                last.text.push_str(&span.text);
                continue;
            }
        }
        merged.push(span);
    }
    merged
}

fn get_keywords_for_ext(ext: &str, file_name: &str) -> &'static [&'static str] {
    if file_name == "Dockerfile" {
        return &[
            "FROM",
            "RUN",
            "CMD",
            "LABEL",
            "EXPOSE",
            "ENV",
            "ADD",
            "COPY",
            "ENTRYPOINT",
            "VOLUME",
            "USER",
            "WORKDIR",
            "ARG",
            "ONBUILD",
            "STOPSIGNAL",
            "HEALTHCHECK",
            "SHELL",
            "AS",
        ];
    }
    match ext {
        "py" | "pyw" => &[
            "import", "from", "def", "class", "return", "if", "else", "elif", "for", "while",
            "try", "except", "finally", "with", "as", "in", "is", "not", "and", "or", "lambda",
            "yield", "pass", "break", "continue", "raise", "assert", "global", "nonlocal", "async",
            "await", "True", "False", "None", "self",
        ],
        "rs" => &[
            "fn", "let", "mut", "pub", "struct", "enum", "impl", "use", "mod", "match", "if",
            "else", "return", "for", "in", "while", "loop", "as", "crate", "self", "Self",
            "super", "where", "async", "await", "trait", "type", "const", "static", "move", "ref",
            "true", "false", "unsafe", "dyn",
        ],
        "js" | "mjs" | "cjs" | "ts" | "mts" | "cts" | "jsx" | "tsx" => &[
            "import", "export", "from", "default", "function", "const", "let", "var", "return",
            "if", "else", "for", "while", "class", "interface", "type", "async", "await", "try",
            "catch", "finally", "new", "this", "typeof", "instanceof", "true", "false", "null",
            "undefined", "yield", "switch", "case", "break", "continue", "throw",
        ],
        "c" | "cpp" | "h" | "hpp" | "cc" | "cxx" => &[
            "int", "char", "void", "bool", "float", "double", "auto", "const", "static", "struct",
            "class", "enum", "union", "namespace", "using", "include", "template", "typename",
            "if", "else", "for", "while", "do", "switch", "case", "break", "continue", "return",
            "new", "delete", "nullptr", "true", "false", "public", "private", "protected",
        ],
        "sh" | "bash" | "zsh" | "ps1" => &[
            "if", "then", "else", "elif", "fi", "for", "in", "do", "done", "case", "esac", "while",
            "return", "exit", "function", "local", "echo", "param", "process",
        ],
        _ => &[],
    }
}

fn tokenize_line(
    line: &str,
    ext: &str,
    file_name: &str,
    keywords: &[&str],
) -> Vec<HighlightSpanData> {
    if line.is_empty() {
        return vec![HighlightSpanData {
            text: " ".to_string(),
            color_rgb: [228, 228, 231],
        }];
    }

    let trimmed = line.trim_start();
    if (ext == "py"
        || ext == "sh"
        || ext == "bash"
        || ext == "yaml"
        || ext == "yml"
        || ext == "toml"
        || ext == "env"
        || file_name.starts_with(".env")
        || file_name.starts_with(".git")
        || file_name == "Dockerfile")
        && trimmed.starts_with('#')
    {
        return vec![HighlightSpanData {
            text: line.to_string(),
            color_rgb: [113, 113, 122],
        }];
    }
    if (ext == "rs"
        || ext == "js"
        || ext == "ts"
        || ext == "jsx"
        || ext == "tsx"
        || ext == "c"
        || ext == "cpp")
        && trimmed.starts_with("//")
    {
        return vec![HighlightSpanData {
            text: line.to_string(),
            color_rgb: [113, 113, 122],
        }];
    }

    if (file_name.starts_with(".env") || ext == "env") && line.contains('=') {
        if let Some((k, v)) = line.split_once('=') {
            return vec![
                HighlightSpanData {
                    text: k.to_string(),
                    color_rgb: [192, 132, 252],
                },
                HighlightSpanData {
                    text: "=".to_string(),
                    color_rgb: [228, 228, 231],
                },
                HighlightSpanData {
                    text: v.to_string(),
                    color_rgb: [134, 239, 172],
                },
            ];
        }
    }

    let mut spans = Vec::new();
    let chars: Vec<char> = line.chars().collect();
    let len = chars.len();
    let mut i = 0;

    while i < len {
        let ch = chars[i];

        if ch.is_whitespace() {
            let start = i;
            while i < len && chars[i].is_whitespace() {
                i += 1;
            }
            let s: String = chars[start..i].iter().collect();
            spans.push(HighlightSpanData {
                text: s,
                color_rgb: [228, 228, 231],
            });
            continue;
        }

        if (ext == "py" || ext == "sh" || ext == "yaml" || ext == "toml") && ch == '#' {
            let s: String = chars[i..].iter().collect();
            spans.push(HighlightSpanData {
                text: s,
                color_rgb: [113, 113, 122],
            });
            break;
        }
        if (ext == "rs" || ext == "js" || ext == "ts" || ext == "c" || ext == "cpp")
            && ch == '/'
            && i + 1 < len
            && chars[i + 1] == '/'
        {
            let s: String = chars[i..].iter().collect();
            spans.push(HighlightSpanData {
                text: s,
                color_rgb: [113, 113, 122],
            });
            break;
        }

        if ch == '"' || ch == '\'' || ch == '`' {
            let quote = ch;
            let start = i;
            i += 1;
            while i < len {
                if chars[i] == '\\' && i + 1 < len {
                    i += 2;
                } else if chars[i] == quote {
                    i += 1;
                    break;
                } else {
                    i += 1;
                }
            }
            let s: String = chars[start..i].iter().collect();
            spans.push(HighlightSpanData {
                text: s,
                color_rgb: [74, 222, 128],
            });
            continue;
        }

        if ch.is_ascii_digit() {
            let start = i;
            while i < len
                && (chars[i].is_ascii_alphanumeric() || chars[i] == '.' || chars[i] == '_')
            {
                i += 1;
            }
            let s: String = chars[start..i].iter().collect();
            spans.push(HighlightSpanData {
                text: s,
                color_rgb: [251, 146, 60],
            });
            continue;
        }

        if ch.is_alphabetic() || ch == '_' {
            let start = i;
            while i < len && (chars[i].is_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            let word: String = chars[start..i].iter().collect();

            let mut next_is_paren = false;
            let mut j = i;
            while j < len && chars[j].is_whitespace() {
                j += 1;
            }
            if j < len && chars[j] == '(' {
                next_is_paren = true;
            }

            if keywords.contains(&word.as_str()) {
                spans.push(HighlightSpanData {
                    text: word,
                    color_rgb: [192, 132, 252],
                });
            } else if next_is_paren {
                spans.push(HighlightSpanData {
                    text: word,
                    color_rgb: [96, 165, 250],
                });
            } else if word.chars().next().map(|c| c.is_uppercase()).unwrap_or(false) {
                spans.push(HighlightSpanData {
                    text: word,
                    color_rgb: [56, 189, 248],
                });
            } else {
                spans.push(HighlightSpanData {
                    text: word,
                    color_rgb: [228, 228, 231],
                });
            }
            continue;
        }

        spans.push(HighlightSpanData {
            text: ch.to_string(),
            color_rgb: [228, 228, 231],
        });
        i += 1;
    }

    spans
}

// -------------------------------------------------------------
// Превью папок
// -------------------------------------------------------------
fn load_folder_preview(
    path: &Path,
    file_name: String,
    file_path: String,
    size_service: Option<&FolderSizeService>,
) -> FilePreviewData {
    let mut entries = Vec::new();
    let mut items_count = 0usize;
    let mut direct_bytes = 0u64;

    if let Ok(dir_entries) = fs::read_dir(path) {
        let mut raw_items: Vec<(bool, String, u64)> = Vec::new();
        for entry in dir_entries.flatten() {
            items_count += 1;
            let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
            let name = entry.file_name().to_string_lossy().to_string();
            let size = if is_dir {
                0
            } else {
                entry.metadata().map(|m| m.len()).unwrap_or(0)
            };
            if !is_dir {
                direct_bytes += size;
            }
            raw_items.push((is_dir, name, size));
        }

        raw_items.sort_by(|a, b| {
            if a.0 != b.0 {
                b.0.cmp(&a.0)
            } else {
                a.1.to_lowercase().cmp(&b.1.to_lowercase())
            }
        });

        for (is_dir, name, size) in raw_items.into_iter().take(100) {
            entries.push(ZipEntryData {
                name,
                size_formatted: if is_dir {
                    "Папка".to_string()
                } else {
                    format_file_size(size)
                },
                is_dir,
            });
        }
    }

    let calc_res = match size_service {
        Some(svc) => svc.get_or_compute(path),
        None => calculate_folder_size(path, &FolderSizeOptions::default()),
    };
    let total_bytes = calc_res.bytes.max(direct_bytes);
    let total_size = if calc_res.bytes >= direct_bytes {
        format_size_human(total_bytes)
    } else {
        format_file_size(total_bytes)
    };

    let tag = FolderRegistry::load()
        .find_by_path(path)
        .map(|r| r.display_tags())
        .unwrap_or_default();

    let tag_badge = if !tag.is_empty() {
        format!(" / Тег: {tag}")
    } else {
        String::new()
    };
    let metadata_badge = format!("Папка / {items_count} элементов / {total_size}{tag_badge}");
    let zip_summary =
        format!("Содержимое папки / {items_count} элементов / Общий размер: {total_size}");

    FilePreviewData {
        file_name,
        file_path,
        file_size: total_size.clone(),
        metadata_badge,
        file_icon: "📁".to_string(),
        file_icon_image: None,
        open_app_icon: None,
        view_mode: ViewMode::Folder,
        image: None,
        image_width: 0,
        image_height: 0,
        has_transparency: false,
        pdf_page_index: 0,
        pdf_page_count: 0,
        code_lines: Vec::new(),
        code_language: String::new(),
        code_stats: String::new(),
        doc_blocks: Vec::new(),
        can_toggle_code: false,
        toggle_preview_label: "Превью".to_string(),
        use_native_host: false,
        webview_content: None,
        alt_code_webview: None,
        pagination_kind: PaginationKind::None,
        page_index: 0,
        page_count: 0,
        zip_entries: entries,
        zip_summary,
        folder_items_count: items_count,
        folder_total_size: total_size,
        folder_tag: tag,
        folder_details: String::new(),
        media_title: String::new(),
        media_info: String::new(),
        action_button_text: "Открыть".to_string(),
    }
}

// -------------------------------------------------------------
// Превью ZIP-архивов
// -------------------------------------------------------------
fn decode_with_codepage(raw: &[u8], codepage: u32) -> Option<String> {
    if raw.is_empty() {
        return Some(String::new());
    }
    // SAFETY: Query required UTF-16 buffer length with `lpWideCharStr = None`.
    let wide_len = unsafe { MultiByteToWideChar(codepage, MB_ERR_INVALID_CHARS, raw, None) };
    if wide_len <= 0 {
        return None;
    }
    let mut wide = vec![0u16; wide_len as usize];
    // SAFETY: `wide` is allocated with exact `wide_len` capacity.
    let written = unsafe {
        MultiByteToWideChar(
            codepage,
            MB_ERR_INVALID_CHARS,
            raw,
            Some(&mut wide),
        )
    };
    if written <= 0 {
        return None;
    }
    Some(String::from_utf16_lossy(&wide[..written as usize]))
}

pub fn decode_zip_entry_name(raw: &[u8]) -> String {
    if let Ok(utf8) = std::str::from_utf8(raw) {
        return utf8.to_string();
    }
    if let Some(oem) = decode_with_codepage(raw, CP_OEMCP) {
        return oem;
    }
    if let Some(ansi) = decode_with_codepage(raw, CP_ACP) {
        return ansi;
    }
    String::from_utf8_lossy(raw).into_owned()
}

fn load_zip_preview(
    path: &Path,
    file_name: &str,
    file_path: &str,
    file_size: &str,
) -> Option<FilePreviewData> {
    let file = fs::File::open(path).ok()?;
    let mut archive = zip::ZipArchive::new(file).ok()?;
    let total_len = archive.len();
    let mut entries = Vec::new();
    let mut total_uncompressed_bytes = 0u64;

    for i in 0..total_len {
        if let Ok(item) = archive.by_index(i) {
            let is_dir = item.is_dir();
            let size = item.size();
            total_uncompressed_bytes += size;

            if entries.len() < 50 {
                entries.push(ZipEntryData {
                    name: decode_zip_entry_name(item.name_raw()),
                    size_formatted: if is_dir {
                        String::new()
                    } else {
                        format_file_size(size)
                    },
                    is_dir,
                });
            }
        }
    }

    let uncompressed_size = format_file_size(total_uncompressed_bytes);
    let metadata_badge = format!("ZIP / {total_len} файлов / {file_size}");
    let zip_summary =
        format!("Всего файлов: {total_len} / Размер без сжатия: {uncompressed_size}");

    Some(FilePreviewData {
        file_name: file_name.to_string(),
        file_path: file_path.to_string(),
        file_size: file_size.to_string(),
        metadata_badge,
        file_icon: "📦".to_string(),
        file_icon_image: None,
        open_app_icon: None,
        view_mode: ViewMode::Zip,
        image: None,
        image_width: 0,
        image_height: 0,
        has_transparency: false,
        pdf_page_index: 0,
        pdf_page_count: 0,
        code_lines: Vec::new(),
        code_language: String::new(),
        code_stats: String::new(),
        doc_blocks: Vec::new(),
        can_toggle_code: false,
        toggle_preview_label: "Превью".to_string(),
        use_native_host: false,
        webview_content: None,
        alt_code_webview: None,
        pagination_kind: PaginationKind::None,
        page_index: 0,
        page_count: 0,
        zip_entries: entries,
        zip_summary,
        folder_items_count: 0,
        folder_total_size: String::new(),
        folder_tag: String::new(),
        folder_details: String::new(),
        media_title: String::new(),
        media_info: String::new(),
        action_button_text: "Открыть".to_string(),
    })
}

// -------------------------------------------------------------
// Вспомогательные функции
// -------------------------------------------------------------
fn detect_language(ext: &str, file_name: &str) -> &'static str {
    if file_name.starts_with(".env") || ext == "env" {
        return "Environment Config";
    }
    if file_name.starts_with(".git") || ext == "gitignore" {
        return "Git Config";
    }
    if file_name == "Dockerfile" {
        return "Dockerfile";
    }
    if file_name == "Makefile" {
        return "Makefile";
    }
    if file_name.starts_with("LICENSE") {
        return "License";
    }
    match ext {
        "rs" => "Rust",
        "py" | "pyw" => "Python",
        "js" | "mjs" | "cjs" => "JavaScript",
        "ts" | "mts" | "cts" => "TypeScript",
        "jsx" => "React JSX",
        "tsx" => "React TSX",
        "json" => "JSON",
        "toml" => "TOML",
        "yaml" | "yml" => "YAML",
        "xml" | "svg" => "XML",
        "html" | "htm" => "HTML",
        "css" | "scss" | "less" => "CSS",
        "c" | "h" => "C",
        "cpp" | "hpp" | "cc" | "cxx" => "C++",
        "cs" => "C#",
        "go" => "Go",
        "java" => "Java",
        "kt" => "Kotlin",
        "swift" => "Swift",
        "sql" => "SQL",
        "sh" | "bash" | "zsh" => "Shell Script",
        "ps1" | "psm1" => "PowerShell",
        "bat" | "cmd" => "Batch",
        "md" | "markdown" => "Markdown",
        "ini" | "cfg" | "conf" => "Config",
        "iss" => "Inno Setup",
        "log" => "Log",
        _ => "Текст",
    }
}

fn get_code_icon(ext: &str, file_name: &str) -> String {
    if file_name.starts_with(".env") || ext == "env" {
        return "🔒".to_string();
    }
    if file_name.starts_with(".git") || ext == "gitignore" {
        return "🐙".to_string();
    }
    if file_name == "Dockerfile" {
        return "🐳".to_string();
    }
    if file_name == "Makefile" {
        return "🛠️".to_string();
    }
    if file_name.starts_with("LICENSE") {
        return "⚖️".to_string();
    }
    match ext {
        "rs" => "🦀".to_string(),
        "py" | "pyw" => "🐍".to_string(),
        "js" | "mjs" | "ts" | "tsx" | "jsx" => "⚡".to_string(),
        "json" | "toml" | "yaml" | "yml" => "⚙️".to_string(),
        "md" | "markdown" => "📝".to_string(),
        "html" | "css" => "🌐".to_string(),
        _ => "📄".to_string(),
    }
}

pub fn format_file_size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} Б")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} КБ", bytes as f64 / 1024.0)
    } else if bytes < 1024 * 1024 * 1024 {
        format!("{:.1} МБ", bytes as f64 / (1024.0 * 1024.0))
    } else {
        format!("{:.2} ГБ", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
    }
}

pub fn extract_shell_thumbnail(path: &Path, max_dim: i32) -> Option<RawImageData> {
    // SAFETY: COM-вызов IShellItemImageFactory с валидным HSTRING; HBITMAP освобождается после чтения.
    unsafe {
        let path_str = path.to_str()?;
        let path_hstring = HSTRING::from(path_str);
        let factory: IShellItemImageFactory =
            SHCreateItemFromParsingName(&path_hstring, None).ok()?;

        let size = SIZE {
            cx: max_dim,
            cy: max_dim,
        };
        let hbitmap = factory.GetImage(size, SIIGBF_THUMBNAILONLY).ok()?;
        if hbitmap.0.is_null() {
            return None;
        }

        let res = icons::hbitmap_to_raw_image(hbitmap);
        let _ = DeleteObject(hbitmap);
        res
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn test_format_file_size() {
        assert_eq!(format_file_size(500), "500 Б");
        assert_eq!(format_file_size(1024), "1.0 КБ");
        assert_eq!(format_file_size(1536), "1.5 КБ");
        assert_eq!(format_file_size(1024 * 1024 * 5), "5.0 МБ");
        assert_eq!(format_file_size(1024 * 1024 * 1024 * 2), "2.00 ГБ");
    }

    #[test]
    fn test_detect_language() {
        assert_eq!(detect_language("rs", "main.rs"), "Rust");
        assert_eq!(detect_language("py", "app.py"), "Python");
        assert_eq!(detect_language("ts", "index.ts"), "TypeScript");
        assert_eq!(detect_language("json", "package.json"), "JSON");
        assert_eq!(detect_language("toml", "Cargo.toml"), "TOML");
        assert_eq!(detect_language("md", "README.md"), "Markdown");
        assert_eq!(detect_language("", ".env"), "Environment Config");
        assert_eq!(detect_language("", ".gitignore"), "Git Config");
        assert_eq!(detect_language("unknown", "other.xyz"), "Текст");
    }

    #[test]
    fn test_code_icon() {
        assert_eq!(get_code_icon("rs", "main.rs"), "🦀");
        assert_eq!(get_code_icon("py", "app.py"), "🐍");
        assert_eq!(get_code_icon("ts", "index.ts"), "⚡");
        assert_eq!(get_code_icon("json", "package.json"), "⚙️");
        assert_eq!(get_code_icon("md", "README.md"), "📝");
        assert_eq!(get_code_icon("", ".env"), "🔒");
        assert_eq!(get_code_icon("other", "unknown.xyz"), "📄");
    }

    #[test]
    fn test_load_code_preview() {
        let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
        let preview = load_file_preview(&manifest);
        assert!(matches!(preview.view_mode, ViewMode::WebView | ViewMode::Code));
        assert_eq!(preview.code_language, "TOML");
        assert!(!preview.code_lines.is_empty());
    }

    #[test]
    fn test_load_folder_preview() {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let preview = load_file_preview(&dir);
        assert_eq!(preview.view_mode, ViewMode::Folder);
        assert!(!preview.zip_entries.is_empty());
        assert!(!preview.folder_total_size.is_empty());
        assert_ne!(preview.folder_total_size, "0 Б");
    }

    #[test]
    fn test_utf16_le_text_preview() {
        let tmp = std::env::temp_dir().join(format!("et_ql_u16_{}.txt", std::process::id()));
        let mut bytes = vec![0xFFu8, 0xFE];
        for unit in "Привет\nLine 2".encode_utf16() {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
        std::fs::write(&tmp, &bytes).unwrap();
        let preview = load_file_preview(&tmp);
        let _ = std::fs::remove_file(&tmp);

        assert!(matches!(preview.view_mode, ViewMode::WebView | ViewMode::Code));
        assert!(preview.metadata_badge.contains("UTF-16 LE"));
        let joined: String = preview.code_lines[0]
            .spans
            .iter()
            .map(|s| s.text.as_str())
            .collect();
        assert!(joined.contains("Привет"));
    }

    #[test]
    fn test_office_docx_fallback_extraction() {
        use std::io::Write;
        let tmp = std::env::temp_dir().join(format!("et_ql_doc_{}.docx", std::process::id()));
        {
            let file = std::fs::File::create(&tmp).unwrap();
            let mut zip = zip::ZipWriter::new(file);
            let options: zip::write::FileOptions<()> = zip::write::FileOptions::default();
            zip.start_file("word/document.xml", options).unwrap();
            zip.write_all(
                br#"<?xml version="1.0" encoding="UTF-8"?><w:document><w:body><w:p><w:r><w:t>Hello &amp; World</w:t></w:r></w:p><w:p><w:r><w:t>Second line</w:t></w:r></w:p></w:body></w:document>"#,
            )
            .unwrap();
            zip.finish().unwrap();
        }
        let preview = load_office_fallback_preview(&tmp);
        let _ = std::fs::remove_file(&tmp);

        assert!(matches!(
            preview.view_mode,
            ViewMode::WebView | ViewMode::Document
        ));
        if preview.view_mode == ViewMode::WebView {
            match preview.webview_content {
                Some(WebViewContent::Html { html, .. }) => {
                    assert!(html.contains("Hello &amp; World"));
                    assert!(html.contains("Second line"));
                }
                _ => panic!("expected Html WebViewContent"),
            }
        } else {
            assert!(preview.doc_blocks.iter().any(|b| b.text == "Hello & World"));
            assert!(preview.doc_blocks.iter().any(|b| b.text == "Second line"));
        }
    }

    #[test]
    fn test_tokenize_line_coalesces_adjacent_spans() {
        let src = "a + b + c";
        let lines = highlight_code_text(src, "txt", "test.txt", 10);
        assert_eq!(lines.len(), 1);
        // Все токены одного цвета должны слиться в 1 спан вместо 9!
        assert_eq!(lines[0].spans.len(), 1);
        assert_eq!(lines[0].spans[0].text, "a + b + c");
    }

    #[test]
    fn test_is_cloud_placeholder_false_for_local() {
        let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
        assert!(!is_cloud_placeholder(&manifest));
    }

    #[test]
    fn test_decode_zip_cp866_cyrillic() {
        // CP866 bytes for "модельки"
        let cp866_bytes = [0xACu8, 0xAE, 0xA4, 0xA5, 0xAB, 0xEC, 0xAA, 0xA8];
        let decoded = decode_with_codepage(&cp866_bytes, 866).unwrap();
        assert_eq!(decoded, "модельки");
        assert_eq!(decode_zip_entry_name("бочка.zip".as_bytes()), "бочка.zip");
    }
}
