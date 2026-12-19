use std::fs;
use std::io::Cursor;
use std::path::PathBuf;

const BRAND_TEMPLATE_ICO: &[u8] = include_bytes!("../assets/brand_folder_template.ico");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CustomIconStyle {
    StandardFolder,
    BrandSymbol,
}

/// RGB to HSL conversion.
/// Returns (h: 0.0..360.0, s: 0.0..1.0, l: 0.0..1.0)
pub fn rgb_to_hsl(r: u8, g: u8, b: u8) -> (f32, f32, f32) {
    let rf = r as f32 / 255.0;
    let gf = g as f32 / 255.0;
    let bf = b as f32 / 255.0;

    let max = rf.max(gf).max(bf);
    let min = rf.min(gf).min(bf);
    let delta = max - min;

    let l = (max + min) / 2.0;

    if delta.abs() < 1e-5 {
        return (0.0, 0.0, l);
    }

    let s = if l <= 0.5 {
        delta / (max + min)
    } else {
        delta / (2.0 - max - min)
    };

    let mut h = if (max - rf).abs() < 1e-5 {
        ((gf - bf) / delta) % 6.0
    } else if (max - gf).abs() < 1e-5 {
        ((bf - rf) / delta) + 2.0
    } else {
        ((rf - gf) / delta) + 4.0
    };

    h *= 60.0;
    if h < 0.0 {
        h += 360.0;
    }

    (h, s.clamp(0.0, 1.0), l.clamp(0.0, 1.0))
}

/// HSL to RGB conversion.
/// h in 0.0..360.0, s in 0.0..1.0, l in 0.0..1.0
pub fn hsl_to_rgb(h: f32, s: f32, l: f32) -> [u8; 3] {
    let h = ((h % 360.0) + 360.0) % 360.0;
    let s = s.clamp(0.0, 1.0);
    let l = l.clamp(0.0, 1.0);

    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let x = c * (1.0 - (((h / 60.0) % 2.0) - 1.0).abs());
    let m = l - c / 2.0;

    let (r_prime, g_prime, b_prime) = if h < 60.0 {
        (c, x, 0.0)
    } else if h < 120.0 {
        (x, c, 0.0)
    } else if h < 180.0 {
        (0.0, c, x)
    } else if h < 240.0 {
        (0.0, x, c)
    } else if h < 300.0 {
        (x, 0.0, c)
    } else {
        (c, 0.0, x)
    };

    [
        ((r_prime + m) * 255.0).round().clamp(0.0, 255.0) as u8,
        ((g_prime + m) * 255.0).round().clamp(0.0, 255.0) as u8,
        ((b_prime + m) * 255.0).round().clamp(0.0, 255.0) as u8,
    ]
}

/// RGB to HSV conversion. Returns `(h: 0..360, s: 0..1, v: 0..1)`.
pub fn rgb_to_hsv(r: u8, g: u8, b: u8) -> (f32, f32, f32) {
    let rf = r as f32 / 255.0;
    let gf = g as f32 / 255.0;
    let bf = b as f32 / 255.0;

    let max = rf.max(gf).max(bf);
    let min = rf.min(gf).min(bf);
    let delta = max - min;

    let v = max;
    let s = if max > 1e-5 { delta / max } else { 0.0 };
    if delta.abs() < 1e-5 {
        return (0.0, 0.0, v);
    }

    let mut h = if (max - rf).abs() < 1e-5 {
        ((gf - bf) / delta) % 6.0
    } else if (max - gf).abs() < 1e-5 {
        ((bf - rf) / delta) + 2.0
    } else {
        ((rf - gf) / delta) + 4.0
    };

    h *= 60.0;
    if h < 0.0 {
        h += 360.0;
    }

    (h, s.clamp(0.0, 1.0), v.clamp(0.0, 1.0))
}

/// HSV to RGB conversion. `h` in `0..360`, `s` in `0..1`, `v` in `0..1`.
pub fn hsv_to_rgb(h: f32, s: f32, v: f32) -> [u8; 3] {
    let h = ((h % 360.0) + 360.0) % 360.0;
    let s = s.clamp(0.0, 1.0);
    let v = v.clamp(0.0, 1.0);

    let c = v * s;
    let x = c * (1.0 - (((h / 60.0) % 2.0) - 1.0).abs());
    let m = v - c;

    let (rp, gp, bp) = if h < 60.0 {
        (c, x, 0.0)
    } else if h < 120.0 {
        (x, c, 0.0)
    } else if h < 180.0 {
        (0.0, c, x)
    } else if h < 240.0 {
        (0.0, x, c)
    } else if h < 300.0 {
        (x, 0.0, c)
    } else {
        (c, 0.0, x)
    };

    [
        ((rp + m) * 255.0).round().clamp(0.0, 255.0) as u8,
        ((gp + m) * 255.0).round().clamp(0.0, 255.0) as u8,
        ((bp + m) * 255.0).round().clamp(0.0, 255.0) as u8,
    ]
}

/// Тинтует цвет пикселя, сохраняя освещенность и бумажный вкладыш.
pub fn tint_pixel(r: u8, g: u8, b: u8, target_h: f32, target_s: f32, target_l: f32) -> [u8; 3] {
    let (_orig_h, orig_s, orig_l) = rgb_to_hsl(r, g, b);

    // Сохраняем белый бумажный лист внутри папки белым
    if orig_l > 0.88 && orig_s < 0.15 {
        return [r, g, b];
    }

    // Сохраняем очень темные линии контура почти черными
    if orig_l < 0.08 {
        return [r, g, b];
    }

    let new_l = if target_l > 0.5 {
        orig_l + (1.0 - orig_l) * ((target_l - 0.5) * 1.2).clamp(0.0, 1.0)
    } else {
        orig_l * (target_l * 2.0).clamp(0.2, 1.0)
    };

    let new_s = (target_s * (0.85 + 0.15 * (1.0 - (orig_l - 0.5).abs()))).clamp(0.0, 1.0);

    hsl_to_rgb(target_h, new_s, new_l.clamp(0.0, 1.0))
}

#[derive(Debug, Clone)]
struct IcoEntryHeader {
    width: u8,
    height: u8,
    color_count: u8,
    reserved: u8,
    planes: u16,
    bit_count: u16,
    bytes_in_res: u32,
    image_offset: u32,
}

/// Применяет HSL перекраску ко всем слоям шаблона ICO и возвращает результирующие байты ICO.
pub fn tint_ico_bytes(template_bytes: &[u8], target_rgb: [u8; 3]) -> Result<Vec<u8>, String> {
    if template_bytes.len() < 6 {
        return Err("Template ICO too small".to_string());
    }

    let reserved = u16::from_le_bytes([template_bytes[0], template_bytes[1]]);
    let ico_type = u16::from_le_bytes([template_bytes[2], template_bytes[3]]);
    let count = u16::from_le_bytes([template_bytes[4], template_bytes[5]]) as usize;

    if reserved != 0 || ico_type != 1 {
        return Err("Invalid ICO header".to_string());
    }

    let dir_size = 6 + count * 16;
    if template_bytes.len() < dir_size {
        return Err("Truncated ICO directory".to_string());
    }

    let (target_h, target_s, target_l) = rgb_to_hsl(target_rgb[0], target_rgb[1], target_rgb[2]);

    let mut entries = Vec::with_capacity(count);
    for i in 0..count {
        let offset = 6 + i * 16;
        let entry = IcoEntryHeader {
            width: template_bytes[offset],
            height: template_bytes[offset + 1],
            color_count: template_bytes[offset + 2],
            reserved: template_bytes[offset + 3],
            planes: u16::from_le_bytes([template_bytes[offset + 4], template_bytes[offset + 5]]),
            bit_count: u16::from_le_bytes([template_bytes[offset + 6], template_bytes[offset + 7]]),
            bytes_in_res: u32::from_le_bytes([
                template_bytes[offset + 8],
                template_bytes[offset + 9],
                template_bytes[offset + 10],
                template_bytes[offset + 11],
            ]),
            image_offset: u32::from_le_bytes([
                template_bytes[offset + 12],
                template_bytes[offset + 13],
                template_bytes[offset + 14],
                template_bytes[offset + 15],
            ]),
        };
        entries.push(entry);
    }

    // Обрабатываем каждый слой изображения
    let mut modified_images = Vec::with_capacity(count);

    for entry in &entries {
        let start = entry.image_offset as usize;
        let end = start + entry.bytes_in_res as usize;
        if end > template_bytes.len() {
            return Err("ICO image data out of bounds".to_string());
        }

        let img_slice = &template_bytes[start..end];

        if img_slice.starts_with(b"\x89PNG\r\n\x1a\n") {
            // PNG формат (обычно 256x256)
            let dynamic_img = image::load_from_memory(img_slice)
                .map_err(|e| format!("PNG decode error: {}", e))?;
            let mut rgba = dynamic_img.to_rgba8();

            for pixel in rgba.pixels_mut() {
                if pixel[3] > 0 {
                    let tinted = tint_pixel(pixel[0], pixel[1], pixel[2], target_h, target_s, target_l);
                    pixel[0] = tinted[0];
                    pixel[1] = tinted[1];
                    pixel[2] = tinted[2];
                }
            }

            let mut png_buf = Vec::new();
            let mut cursor = Cursor::new(&mut png_buf);
            rgba.write_to(&mut cursor, image::ImageFormat::Png)
                .map_err(|e| format!("PNG encode error: {}", e))?;

            modified_images.push(png_buf);
        } else if img_slice.len() >= 40 && u32::from_le_bytes([img_slice[0], img_slice[1], img_slice[2], img_slice[3]]) == 40 {
            // DIB (Windows BITMAPINFOHEADER)
            let mut dib_bytes = img_slice.to_vec();
            let width = i32::from_le_bytes([dib_bytes[4], dib_bytes[5], dib_bytes[6], dib_bytes[7]]).abs() as usize;
            let height_doubled = i32::from_le_bytes([dib_bytes[8], dib_bytes[9], dib_bytes[10], dib_bytes[11]]).abs() as usize;
            let height = height_doubled / 2;
            let bit_count = u16::from_le_bytes([dib_bytes[14], dib_bytes[15]]) as usize;

            if bit_count == 32 {
                let pixel_data_offset = 40;
                let pixel_bytes_count = width * height * 4;

                if dib_bytes.len() >= pixel_data_offset + pixel_bytes_count {
                    for chunk in dib_bytes[pixel_data_offset..pixel_data_offset + pixel_bytes_count].chunks_exact_mut(4) {
                        let b = chunk[0];
                        let g = chunk[1];
                        let r = chunk[2];
                        let a = chunk[3];

                        if a > 0 {
                            let tinted = tint_pixel(r, g, b, target_h, target_s, target_l);
                            chunk[0] = tinted[2]; // B
                            chunk[1] = tinted[1]; // G
                            chunk[2] = tinted[0]; // R
                        }
                    }
                }
            }

            modified_images.push(dib_bytes);
        } else {
            // Неизвестный формат - сохраняем как есть
            modified_images.push(img_slice.to_vec());
        }
    }

    // Собираем обратно ICO файл
    let mut out = Vec::new();
    out.extend_from_slice(&template_bytes[0..6]); // Reserved, Type, Count

    let mut current_offset = (6 + count * 16) as u32;

    for (i, entry) in entries.iter().enumerate() {
        let img_len = modified_images[i].len() as u32;
        out.push(entry.width);
        out.push(entry.height);
        out.push(entry.color_count);
        out.push(entry.reserved);
        out.extend_from_slice(&entry.planes.to_le_bytes());
        out.extend_from_slice(&entry.bit_count.to_le_bytes());
        out.extend_from_slice(&img_len.to_le_bytes());
        out.extend_from_slice(&current_offset.to_le_bytes());

        current_offset += img_len;
    }

    for img_data in modified_images {
        out.extend_from_slice(&img_data);
    }

    Ok(out)
}

/// Находит эталонный серый значок Windows 11
pub fn find_template_icon() -> Result<PathBuf, String> {
    // 1. Проверяем AppData
    if let Ok(app_data) = std::env::var("APPDATA") {
        let p = PathBuf::from(app_data).join("ExplorerTags").join("Icons").join("Gray 1 Folder.ico");
        if p.is_file() {
            return Ok(p);
        }
    }

    // 2. Проверяем каталог приложения
    if let Ok(exe_dir) = std::env::current_exe() {
        if let Some(parent) = exe_dir.parent() {
            let p = parent.join("Icons").join("Gray 1 Folder.ico");
            if p.is_file() {
                return Ok(p);
            }
        }
    }

    // 3. Проверяем относительный путь
    let relative = PathBuf::from("Icons").join("Gray 1 Folder.ico");
    if relative.is_file() {
        return Ok(relative);
    }

    Err("Шаблон Gray 1 Folder.ico не найден".to_string())
}

/// Получает или генерирует кастомную иконку папки целевого цвета (RGB).
/// Кэширует в %APPDATA%\ExplorerTags\CustomIcons\folder_<HEX>.ico
pub fn get_or_create_tinted_icon(target_rgb: [u8; 3]) -> Result<PathBuf, String> {
    let hex = format!("{:02X}{:02X}{:02X}", target_rgb[0], target_rgb[1], target_rgb[2]);

    let app_dir = if let Ok(app_data) = std::env::var("APPDATA") {
        PathBuf::from(app_data).join("ExplorerTags")
    } else {
        PathBuf::from(".").join("ExplorerTags")
    };

    let cache_dir = app_dir.join("CustomIcons");
    fs::create_dir_all(&cache_dir).map_err(|e| e.to_string())?;

    let icon_path = cache_dir.join(format!("folder_{}.ico", hex));
    if icon_path.is_file() {
        return Ok(icon_path);
    }

    let template_path = find_template_icon()?;
    let template_bytes = fs::read(&template_path).map_err(|e| e.to_string())?;

    let tinted_bytes = tint_ico_bytes(&template_bytes, target_rgb)?;
    fs::write(&icon_path, tinted_bytes).map_err(|e| e.to_string())?;

    Ok(icon_path)
}

/// Применяет HSL перекраску к встроенному фирменному шаблону ExplorerVision (без рамки).
pub fn tint_brand_ico_bytes(target_rgb: [u8; 3]) -> Result<Vec<u8>, String> {
    tint_ico_bytes(BRAND_TEMPLATE_ICO, target_rgb)
}

/// Получает или генерирует кастомную фирменную иконку-символ ExplorerVision целевого цвета (RGB).
/// Кэширует в %APPDATA%\ExplorerTags\CustomIcons\brand_<HEX>.ico
pub fn get_or_create_tinted_brand_icon(target_rgb: [u8; 3]) -> Result<PathBuf, String> {
    let hex = format!("{:02X}{:02X}{:02X}", target_rgb[0], target_rgb[1], target_rgb[2]);

    let app_dir = if let Ok(app_data) = std::env::var("APPDATA") {
        PathBuf::from(app_data).join("ExplorerTags")
    } else {
        PathBuf::from(".").join("ExplorerTags")
    };

    let cache_dir = app_dir.join("CustomIcons");
    fs::create_dir_all(&cache_dir).map_err(|e| e.to_string())?;

    let icon_path = cache_dir.join(format!("brand_{}.ico", hex));
    if icon_path.is_file() {
        return Ok(icon_path);
    }

    let tinted_bytes = tint_brand_ico_bytes(target_rgb)?;
    fs::write(&icon_path, tinted_bytes).map_err(|e| e.to_string())?;

    Ok(icon_path)
}

/// Получает или генерирует кастомную иконку выбранного стиля (`StandardFolder` или `BrandSymbol`).
pub fn get_or_create_styled_tinted_icon(
    target_rgb: [u8; 3],
    style: CustomIconStyle,
) -> Result<PathBuf, String> {
    match style {
        CustomIconStyle::StandardFolder => get_or_create_tinted_icon(target_rgb),
        CustomIconStyle::BrandSymbol => get_or_create_tinted_brand_icon(target_rgb),
    }
}

/// Рендерит предпросмотр иконки в памяти (RGBA8) без записи на диск — для плавного живого колорпикера.
pub fn render_tinted_preview_rgba(
    target_rgb: [u8; 3],
    style: CustomIconStyle,
) -> Result<(Vec<u8>, u32, u32), String> {
    let tinted_ico = match style {
        CustomIconStyle::StandardFolder => {
            let template_path = find_template_icon()?;
            let template_bytes = fs::read(&template_path).map_err(|e| e.to_string())?;
            tint_ico_bytes(&template_bytes, target_rgb)?
        }
        CustomIconStyle::BrandSymbol => tint_brand_ico_bytes(target_rgb)?,
    };

    let dyn_img = image::load_from_memory(&tinted_ico).map_err(|e| e.to_string())?;
    let rgba = dyn_img.into_rgba8();
    let (w, h) = rgba.dimensions();
    Ok((rgba.into_raw(), w, h))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_tint_brand_ico_bytes_produces_valid_ico() {
        let bytes = tint_brand_ico_bytes([0x38, 0xBD, 0xF8]).expect("brand tint should succeed");
        assert!(bytes.len() > 100);
        let decoded = image::load_from_memory(&bytes).expect("generated brand ICO must decode");
        assert!(decoded.width() >= 16);
    }

    #[test]
    fn test_hsv_rgb_roundtrip() {
        for rgb in [
            [0x8B, 0x5C, 0xF6],
            [0x38, 0xBD, 0xF8],
            [0x10, 0xB9, 0x81],
            [0xFF, 0x00, 0x00],
            [0xFF, 0xFF, 0xFF],
            [0x00, 0x00, 0x00],
        ] {
            let (h, s, v) = rgb_to_hsv(rgb[0], rgb[1], rgb[2]);
            let back = hsv_to_rgb(h, s, v);
            for i in 0..3 {
                assert!((rgb[i] as i16 - back[i] as i16).abs() <= 1);
            }
        }
    }

    #[test]
    fn test_render_tinted_preview_rgba_brand_symbol() {
        let (rgba, w, h) =
            render_tinted_preview_rgba([0x8B, 0x5C, 0xF6], CustomIconStyle::BrandSymbol)
                .expect("in-memory preview should succeed");
        assert!(w >= 16 && h >= 16);
        assert_eq!(rgba.len(), (w * h * 4) as usize);
    }
}
