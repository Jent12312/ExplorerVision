use windows::core::PCWSTR;
use windows::Win32::System::Registry::{
    RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY_CURRENT_USER, KEY_READ, REG_DWORD,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SystemTheme {
    pub is_dark: bool,
    pub accent_rgb: [u8; 3],
}

/// Фирменный акцент ExplorerTags (Solo Leveling Shadow Violet).
pub const BRAND_ACCENT_DARK_RGB: [u8; 3] = [0x8B, 0x5C, 0xF6];
pub const BRAND_ACCENT_LIGHT_RGB: [u8; 3] = [0x7C, 0x3A, 0xED];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccentPreset {
    Violet,
    System,
    Cyan,
    Emerald,
    Graphite,
}

impl AccentPreset {
    pub fn from_str_key(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "system" | "windows" => Self::System,
            "cyan" | "ice" => Self::Cyan,
            "emerald" | "green" => Self::Emerald,
            "graphite" | "neutral" | "mono" => Self::Graphite,
            _ => Self::Violet,
        }
    }

    pub fn as_str_key(self) -> &'static str {
        match self {
            Self::Violet => "violet",
            Self::System => "system",
            Self::Cyan => "cyan",
            Self::Emerald => "emerald",
            Self::Graphite => "graphite",
        }
    }

    pub fn from_index(idx: i32) -> Self {
        match idx {
            1 => Self::System,
            2 => Self::Cyan,
            3 => Self::Emerald,
            4 => Self::Graphite,
            _ => Self::Violet,
        }
    }

    pub fn as_index(self) -> i32 {
        match self {
            Self::Violet => 0,
            Self::System => 1,
            Self::Cyan => 2,
            Self::Emerald => 3,
            Self::Graphite => 4,
        }
    }
}

/// Читает системный цвет акцента Windows из `HKCU\Software\Microsoft\Windows\DWM\AccentColor` (ABGR).
pub fn read_windows_accent_rgb() -> Option<[u8; 3]> {
    let abgr = read_hkcu_dword("Software\\Microsoft\\Windows\\DWM", "AccentColor")?;
    let rgb = decode_abgr_accent(abgr);
    if rgb == [0, 0, 0] {
        None
    } else {
        Some(rgb)
    }
}

fn decode_abgr_accent(abgr: u32) -> [u8; 3] {
    [
        (abgr & 0xFF) as u8,
        ((abgr >> 8) & 0xFF) as u8,
        ((abgr >> 16) & 0xFF) as u8,
    ]
}

fn resolve_accent_rgb(preset: AccentPreset, is_dark: bool) -> [u8; 3] {
    match preset {
        AccentPreset::Violet => {
            if is_dark {
                BRAND_ACCENT_DARK_RGB
            } else {
                BRAND_ACCENT_LIGHT_RGB
            }
        }
        AccentPreset::System => read_windows_accent_rgb().unwrap_or(if is_dark {
            BRAND_ACCENT_DARK_RGB
        } else {
            BRAND_ACCENT_LIGHT_RGB
        }),
        AccentPreset::Cyan => {
            if is_dark {
                [0x38, 0xBD, 0xF8]
            } else {
                [0x02, 0x84, 0xC7]
            }
        }
        AccentPreset::Emerald => {
            if is_dark {
                [0x10, 0xB9, 0x81]
            } else {
                [0x05, 0x96, 0x69]
            }
        }
        AccentPreset::Graphite => {
            if is_dark {
                [0xA1, 0xA1, 0xAA]
            } else {
                [0x52, 0x52, 0x5B]
            }
        }
    }
}

impl Default for SystemTheme {
    fn default() -> Self {
        Self {
            is_dark: true,
            accent_rgb: BRAND_ACCENT_DARK_RGB,
        }
    }
}

fn read_hkcu_dword(subkey: &str, value_name: &str) -> Option<u32> {
    let subkey_w: Vec<u16> = subkey.encode_utf16().chain(std::iter::once(0)).collect();
    let val_w: Vec<u16> = value_name.encode_utf16().chain(std::iter::once(0)).collect();

    let mut hkey = windows::Win32::System::Registry::HKEY::default();
    // SAFETY: `subkey_w` валидная NUL-терминированная UTF-16 строка.
    let opened = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey_w.as_ptr()),
            0,
            KEY_READ,
            &mut hkey,
        )
        .is_ok()
    };
    if !opened {
        return None;
    }

    let mut data: u32 = 0;
    let mut size: u32 = std::mem::size_of::<u32>() as u32;
    let mut reg_type = REG_DWORD;
    // SAFETY: `hkey` открыт, `data` имеет размер 4 байта.
    let ok = unsafe {
        RegQueryValueExW(
            hkey,
            PCWSTR(val_w.as_ptr()),
            None,
            Some(&mut reg_type),
            Some(&mut data as *mut u32 as *mut u8),
            Some(&mut size),
        )
        .is_ok()
    };
    // SAFETY: Закрываем открытый дескриптор реестра.
    unsafe {
        let _ = RegCloseKey(hkey);
    }

    if ok && reg_type == REG_DWORD && size == 4 {
        Some(data)
    } else {
        None
    }
}

/// Читает тему приложений Windows (`AppsUseLightTheme`) и возвращает тему с выбранным пресетом акцента.
pub fn detect_theme_with_accent(override_mode: &str, accent_preset: &str) -> SystemTheme {
    let is_dark = match override_mode {
        "dark" => true,
        "light" => false,
        _ => read_hkcu_dword(
            "Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize",
            "AppsUseLightTheme",
        )
        .map(|v| v == 0)
        .unwrap_or(true),
    };

    let preset = AccentPreset::from_str_key(accent_preset);
    let accent_rgb = resolve_accent_rgb(preset, is_dark);

    SystemTheme {
        is_dark,
        accent_rgb,
    }
}

/// Читает тему приложений Windows (`AppsUseLightTheme`) и возвращает фирменный акцент ExplorerTags.
pub fn detect_system_theme(override_mode: &str) -> SystemTheme {
    detect_theme_with_accent(override_mode, "violet")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_theme_override_modes() {
        assert!(detect_system_theme("dark").is_dark);
        assert!(!detect_system_theme("light").is_dark);
    }

    #[test]
    fn brand_theme_uses_solo_leveling_violet_accent() {
        let dark = detect_system_theme("dark");
        assert!(dark.is_dark);
        assert_eq!(dark.accent_rgb, [0x8B, 0x5C, 0xF6]);

        let light = detect_system_theme("light");
        assert!(!light.is_dark);
        assert_eq!(light.accent_rgb, [0x7C, 0x3A, 0xED]);
    }

    #[test]
    fn accent_presets_resolve_expected_colors() {
        assert_eq!(
            detect_theme_with_accent("dark", "cyan").accent_rgb,
            [0x38, 0xBD, 0xF8]
        );
        assert_eq!(
            detect_theme_with_accent("light", "cyan").accent_rgb,
            [0x02, 0x84, 0xC7]
        );
        assert_eq!(
            detect_theme_with_accent("dark", "emerald").accent_rgb,
            [0x10, 0xB9, 0x81]
        );
        assert_eq!(
            detect_theme_with_accent("dark", "graphite").accent_rgb,
            [0xA1, 0xA1, 0xAA]
        );
        assert_eq!(AccentPreset::from_index(2), AccentPreset::Cyan);
        assert_eq!(AccentPreset::Cyan.as_index(), 2);
        assert_eq!(decode_abgr_accent(0xFF_F6_5C_8B), [0x8B, 0x5C, 0xF6]);
    }
}
