use explorer_glass_core::{
    ExplorerBackdropMode, GlassConfig, NoisePattern, TaskbarStateProfile, TintSpec,
};
use explorer_glass_dwm::DwmBackendCapability;

use crate::explorer_fx::{BorderMode, ExplorerFxConfig};

pub fn mode_to_index(mode: ExplorerBackdropMode) -> i32 {
    match mode {
        ExplorerBackdropMode::Off => 0,
        ExplorerBackdropMode::Layered => 1,
        ExplorerBackdropMode::Glass => 2,
    }
}

pub fn index_to_mode(idx: i32) -> ExplorerBackdropMode {
    match idx {
        1 => ExplorerBackdropMode::Layered,
        2 => ExplorerBackdropMode::Glass,
        _ => ExplorerBackdropMode::Off,
    }
}

pub fn noise_to_index(pattern: NoisePattern) -> i32 {
    match pattern {
        NoisePattern::FineSand => 0,
        NoisePattern::CoarseMatte => 1,
        NoisePattern::RoughFrost => 2,
    }
}

pub fn index_to_noise(idx: i32) -> NoisePattern {
    match idx {
        1 => NoisePattern::CoarseMatte,
        2 => NoisePattern::RoughFrost,
        _ => NoisePattern::FineSand,
    }
}

pub fn format_rgb_hex(r: u8, g: u8, b: u8) -> String {
    format!("{r:02X}{g:02X}{b:02X}")
}

pub fn parse_tint_hex(raw: &str) -> Option<[u8; 3]> {
    let clean = raw.trim().trim_start_matches('#');
    if clean.len() != 6 || !clean.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let r = u8::from_str_radix(&clean[0..2], 16).ok()?;
    let g = u8::from_str_radix(&clean[2..4], 16).ok()?;
    let b = u8::from_str_radix(&clean[4..6], 16).ok()?;
    Some([r, g, b])
}

pub fn format_backend_status(cap: &DwmBackendCapability, kill_switch: bool) -> (String, String) {
    if kill_switch {
        return (
            "Аварийный режим".to_string(),
            "Стекло принудительно отключено (Ctrl+Alt+Shift+G). Выберите режим «Стекло», чтобы включить снова.".to_string(),
        );
    }

    match cap {
        DwmBackendCapability::Win10SharedVisual { .. } => (
            "Win10 Shared Visual".to_string(),
            "Аппаратный DirectComposition (DWM #163/#164). Изменения применяются мгновенно без перезапуска Проводника.".to_string(),
        ),
        DwmBackendCapability::Win11HostBackdrop => (
            "Win11 HostBackdrop".to_string(),
            "Аппаратный DirectComposition HostBackdrop. Изменения применяются мгновенно без перезапуска Проводника.".to_string(),
        ),
        DwmBackendCapability::FallbackFrosted { reason } => (
            "Fallback Frosted".to_string(),
            format!("Резервный режим тонированного стекла: {reason}"),
        ),
    }
}

pub fn taskbar_profile_for_index(cfg: &GlassConfig, idx: i32) -> TaskbarStateProfile {
    match idx {
        1 => cfg.taskbar.normal,
        2 => cfg.taskbar.maximized,
        3 => cfg.taskbar.start_or_search,
        _ => cfg.taskbar.desktop,
    }
}

pub fn taskbar_profile_mut(cfg: &mut GlassConfig, idx: i32) -> &mut TaskbarStateProfile {
    match idx {
        1 => &mut cfg.taskbar.normal,
        2 => &mut cfg.taskbar.maximized,
        3 => &mut cfg.taskbar.start_or_search,
        _ => &mut cfg.taskbar.desktop,
    }
}

pub fn apply_glass_preset(cfg: &mut GlassConfig, preset_idx: i32) {
    cfg.mode = ExplorerBackdropMode::Glass;
    match preset_idx {
        1 => {
            // Светлый чистый
            cfg.blur_radius = 34.0;
            cfg.saturation = 1.50;
            cfg.noise_pattern = NoisePattern::FineSand;
            cfg.noise_intensity = 0.08;
            cfg.highlight_enabled = true;
            cfg.highlight_opacity = 0.22;
            cfg.corner_radius = 10.0;
            cfg.dark_tint = TintSpec {
                r: 22,
                g: 26,
                b: 36,
                opacity: 0.34,
            };
            cfg.light_tint = TintSpec {
                r: 248,
                g: 250,
                b: 254,
                opacity: 0.56,
            };
        }
        2 => {
            // Кристальный
            cfg.blur_radius = 18.0;
            cfg.saturation = 1.65;
            cfg.noise_pattern = NoisePattern::CoarseMatte;
            cfg.noise_intensity = 0.06;
            cfg.highlight_enabled = true;
            cfg.highlight_opacity = 0.26;
            cfg.corner_radius = 12.0;
            cfg.dark_tint = TintSpec {
                r: 12,
                g: 16,
                b: 24,
                opacity: 0.28,
            };
            cfg.light_tint = TintSpec {
                r: 242,
                g: 247,
                b: 255,
                opacity: 0.44,
            };
        }
        _ => {
            // Тёмный матовый
            cfg.blur_radius = 28.0;
            cfg.saturation = 1.35;
            cfg.noise_pattern = NoisePattern::FineSand;
            cfg.noise_intensity = 0.14;
            cfg.highlight_enabled = true;
            cfg.highlight_opacity = 0.16;
            cfg.corner_radius = 8.0;
            cfg.dark_tint = TintSpec {
                r: 16,
                g: 18,
                b: 24,
                opacity: 0.48,
            };
            cfg.light_tint = TintSpec {
                r: 244,
                g: 246,
                b: 250,
                opacity: 0.62,
            };
        }
    }
    *cfg = cfg.clamped();
}

pub fn reconcile_mode_selection(
    target: ExplorerBackdropMode,
    glass_cfg: &mut GlassConfig,
    fx_cfg: &mut ExplorerFxConfig,
) -> bool {
    glass_cfg.mode = target;
    let prev_opacity = fx_cfg.opacity_enabled;
    let prev_border = fx_cfg.border_mode;

    match target {
        ExplorerBackdropMode::Glass => {
            fx_cfg.opacity_enabled = false;
            fx_cfg.border_mode = BorderMode::Default;
        }
        ExplorerBackdropMode::Layered => {
            fx_cfg.opacity_enabled = true;
        }
        ExplorerBackdropMode::Off => {
            fx_cfg.opacity_enabled = false;
        }
    }

    fx_cfg.opacity_enabled != prev_opacity || fx_cfg.border_mode != prev_border
}

pub fn reconcile_fx_toggle(fx_cfg: &ExplorerFxConfig, glass_cfg: &mut GlassConfig) -> bool {
    if fx_cfg.opacity_enabled && glass_cfg.mode != ExplorerBackdropMode::Layered {
        glass_cfg.mode = ExplorerBackdropMode::Layered;
        return true;
    }
    if !fx_cfg.opacity_enabled && glass_cfg.mode == ExplorerBackdropMode::Layered {
        glass_cfg.mode = ExplorerBackdropMode::Off;
        return true;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_mode_and_noise_roundtrips() {
        for mode in [
            ExplorerBackdropMode::Off,
            ExplorerBackdropMode::Layered,
            ExplorerBackdropMode::Glass,
        ] {
            assert_eq!(index_to_mode(mode_to_index(mode)), mode);
        }
        assert_eq!(index_to_mode(99), ExplorerBackdropMode::Off);

        for pattern in [
            NoisePattern::FineSand,
            NoisePattern::CoarseMatte,
            NoisePattern::RoughFrost,
        ] {
            assert_eq!(index_to_noise(noise_to_index(pattern)), pattern);
        }
        assert_eq!(index_to_noise(-1), NoisePattern::FineSand);
    }

    #[test]
    fn test_hex_format_and_parse() {
        assert_eq!(format_rgb_hex(16, 18, 24), "101218");
        assert_eq!(format_rgb_hex(244, 246, 250), "F4F6FA");
        assert_eq!(parse_tint_hex("#101218"), Some([16, 18, 24]));
        assert_eq!(parse_tint_hex("  f4f6fa "), Some([244, 246, 250]));
        assert_eq!(parse_tint_hex("#12345"), None);
        assert_eq!(parse_tint_hex("ZZZZZZ"), None);
    }

    #[test]
    fn test_presets_are_clamped_and_enable_glass() {
        for idx in 0..=2 {
            let mut cfg = GlassConfig::default();
            apply_glass_preset(&mut cfg, idx);
            assert_eq!(cfg.mode, ExplorerBackdropMode::Glass);
            assert_eq!(cfg, cfg.clamped());
        }
    }

    #[test]
    fn test_backend_status_has_no_bullet_debris() {
        let caps = [
            DwmBackendCapability::Win10SharedVisual {
                update_flags: 1,
                use_unit_scale: true,
            },
            DwmBackendCapability::Win11HostBackdrop,
            DwmBackendCapability::FallbackFrosted {
                reason: "test".to_string(),
            },
        ];

        for cap in &caps {
            let (badge, detail) = format_backend_status(cap, false);
            assert!(!badge.is_empty());
            assert!(!detail.is_empty());
            assert!(!badge.contains('•'));
            assert!(!detail.contains('•'));
        }

        let (k_badge, k_detail) = format_backend_status(&caps[0], true);
        assert_eq!(k_badge, "Аварийный режим");
        assert!(!k_detail.contains('•'));
    }

    #[test]
    fn test_mutual_exclusion_between_glass_and_layered_fx() {
        let mut glass = GlassConfig::default();
        let mut fx = ExplorerFxConfig::default();
        fx.opacity_enabled = true;
        fx.border_mode = BorderMode::FullBorderless;

        let changed = reconcile_mode_selection(ExplorerBackdropMode::Glass, &mut glass, &mut fx);
        assert!(changed);
        assert_eq!(glass.mode, ExplorerBackdropMode::Glass);
        assert!(!fx.opacity_enabled);
        assert_eq!(fx.border_mode, BorderMode::Default);

        let changed_layered =
            reconcile_mode_selection(ExplorerBackdropMode::Layered, &mut glass, &mut fx);
        assert!(changed_layered);
        assert_eq!(glass.mode, ExplorerBackdropMode::Layered);
        assert!(fx.opacity_enabled);

        fx.opacity_enabled = false;
        assert!(reconcile_fx_toggle(&fx, &mut glass));
        assert_eq!(glass.mode, ExplorerBackdropMode::Off);

        fx.opacity_enabled = true;
        glass.mode = ExplorerBackdropMode::Glass;
        assert!(reconcile_fx_toggle(&fx, &mut glass));
        assert_eq!(glass.mode, ExplorerBackdropMode::Layered);
    }
}
