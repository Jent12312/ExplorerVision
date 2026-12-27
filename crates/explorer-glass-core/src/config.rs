use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum ExplorerBackdropMode {
    #[default]
    Off,
    Layered,
    Glass,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum NoisePattern {
    #[default]
    FineSand,
    CoarseMatte,
    RoughFrost,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum HighlightEdge {
    #[default]
    Top,
    Bottom,
    Left,
    Right,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TaskbarVisualState {
    Desktop,
    Normal,
    Maximized,
    StartOrSearch,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct TintSpec {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub opacity: f32,
}

impl Default for TintSpec {
    fn default() -> Self {
        Self {
            r: 24,
            g: 26,
            b: 32,
            opacity: 0.42,
        }
    }
}

impl TintSpec {
    pub fn clamped(self) -> Self {
        Self {
            r: self.r,
            g: self.g,
            b: self.b,
            opacity: self.opacity.clamp(0.0, 0.95),
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct ExplorerGlassAreas {
    pub titlebar: bool,
    pub address_bar: bool,
    pub toolbar: bool,
    pub nav_pane: bool,
    pub items_view: bool,
    pub scrollbars: bool,
    pub status_bar: bool,
}

impl Default for ExplorerGlassAreas {
    fn default() -> Self {
        Self {
            titlebar: true,
            address_bar: true,
            toolbar: true,
            nav_pane: true,
            items_view: true,
            scrollbars: true,
            status_bar: true,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct TaskbarStateProfile {
    pub blur_radius: f32,
    pub tint_opacity: f32,
    pub noise_intensity: f32,
    pub highlight_opacity: f32,
}

impl Default for TaskbarStateProfile {
    fn default() -> Self {
        Self {
            blur_radius: 22.0,
            tint_opacity: 0.36,
            noise_intensity: 0.06,
            highlight_opacity: 0.16,
        }
    }
}

impl TaskbarStateProfile {
    pub fn clamped(self) -> Self {
        Self {
            blur_radius: self.blur_radius.clamp(0.0, 60.0),
            tint_opacity: self.tint_opacity.clamp(0.0, 0.95),
            noise_intensity: self.noise_intensity.clamp(0.0, 0.25),
            highlight_opacity: self.highlight_opacity.clamp(0.0, 0.5),
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct TaskbarGlassConfig {
    pub enabled: bool,
    pub per_state_profiles: bool,
    pub animation_ms: u32,
    pub desktop: TaskbarStateProfile,
    pub normal: TaskbarStateProfile,
    pub maximized: TaskbarStateProfile,
    pub start_or_search: TaskbarStateProfile,
}

impl Default for TaskbarGlassConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            per_state_profiles: false,
            animation_ms: 150,
            desktop: TaskbarStateProfile {
                blur_radius: 18.0,
                tint_opacity: 0.22,
                noise_intensity: 0.05,
                highlight_opacity: 0.14,
            },
            normal: TaskbarStateProfile {
                blur_radius: 24.0,
                tint_opacity: 0.38,
                noise_intensity: 0.06,
                highlight_opacity: 0.16,
            },
            maximized: TaskbarStateProfile {
                blur_radius: 28.0,
                tint_opacity: 0.62,
                noise_intensity: 0.05,
                highlight_opacity: 0.12,
            },
            start_or_search: TaskbarStateProfile {
                blur_radius: 30.0,
                tint_opacity: 0.56,
                noise_intensity: 0.07,
                highlight_opacity: 0.18,
            },
        }
    }
}

impl TaskbarGlassConfig {
    pub fn clamped(self) -> Self {
        Self {
            enabled: self.enabled,
            per_state_profiles: self.per_state_profiles,
            animation_ms: self.animation_ms.clamp(0, 600),
            desktop: self.desktop.clamped(),
            normal: self.normal.clamped(),
            maximized: self.maximized.clamped(),
            start_or_search: self.start_or_search.clamped(),
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct ShellSurfacesConfig {
    pub tray_overflow: bool,
    pub start_menu: bool,
    pub search: bool,
}

impl Default for ShellSurfacesConfig {
    fn default() -> Self {
        Self {
            tray_overflow: true,
            start_menu: true,
            search: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct GlassConfig {
    pub mode: ExplorerBackdropMode,
    pub blur_radius: f32,
    pub saturation: f32,
    pub noise_pattern: NoisePattern,
    pub noise_intensity: f32,
    pub highlight_enabled: bool,
    pub highlight_opacity: f32,
    pub corner_radius: f32,
    pub dark_tint: TintSpec,
    pub light_tint: TintSpec,
    pub explorer_areas: ExplorerGlassAreas,
    pub taskbar: TaskbarGlassConfig,
    pub shell_surfaces: ShellSurfacesConfig,
    pub apply_to_tray_window: bool,
}

impl Default for GlassConfig {
    fn default() -> Self {
        Self {
            mode: ExplorerBackdropMode::Off,
            blur_radius: 28.0,
            saturation: 1.35,
            noise_pattern: NoisePattern::FineSand,
            noise_intensity: 0.14,
            highlight_enabled: true,
            highlight_opacity: 0.16,
            corner_radius: 8.0,
            dark_tint: TintSpec {
                r: 16,
                g: 18,
                b: 24,
                opacity: 0.48,
            },
            light_tint: TintSpec {
                r: 244,
                g: 246,
                b: 250,
                opacity: 0.62,
            },
            explorer_areas: ExplorerGlassAreas::default(),
            taskbar: TaskbarGlassConfig::default(),
            shell_surfaces: ShellSurfacesConfig::default(),
            apply_to_tray_window: false,
        }
    }
}

impl GlassConfig {
    pub fn clamped(&self) -> Self {
        Self {
            mode: self.mode,
            blur_radius: self.blur_radius.clamp(0.0, 60.0),
            saturation: self.saturation.clamp(0.0, 2.0),
            noise_pattern: self.noise_pattern,
            noise_intensity: self.noise_intensity.clamp(0.0, 0.60),
            highlight_enabled: self.highlight_enabled,
            highlight_opacity: self.highlight_opacity.clamp(0.0, 0.5),
            corner_radius: self.corner_radius.clamp(0.0, 24.0),
            dark_tint: self.dark_tint.clamped(),
            light_tint: self.light_tint.clamped(),
            explorer_areas: self.explorer_areas,
            taskbar: self.taskbar.clamped(),
            shell_surfaces: self.shell_surfaces,
            apply_to_tray_window: self.apply_to_tray_window,
        }
    }

    pub fn shell_flyout_surface_style(&self, is_dark: bool, corner_radius: f32) -> SurfaceStyle {
        let mut style = self.surface_style_for_theme(is_dark);
        style.corner_radius = corner_radius.clamp(0.0, 24.0);
        style
    }

    pub fn surface_style_for_theme(&self, is_dark: bool) -> SurfaceStyle {
        let cfg = self.clamped();
        let tint = if is_dark { cfg.dark_tint } else { cfg.light_tint };
        SurfaceStyle {
            blur_radius: cfg.blur_radius,
            saturation: if is_dark {
                cfg.saturation
            } else {
                (cfg.saturation * 1.25).min(2.0)
            },
            color_scale: if is_dark { 0.86 } else { 0.62 },
            luminosity_lift: if is_dark { 0.0 } else { 0.36 },
            tint,
            noise_pattern: cfg.noise_pattern,
            noise_intensity: cfg.noise_intensity,
            highlight_edge: if cfg.highlight_enabled {
                HighlightEdge::Top
            } else {
                HighlightEdge::None
            },
            highlight_opacity: if !cfg.highlight_enabled {
                0.0
            } else if is_dark {
                cfg.highlight_opacity
            } else {
                (cfg.highlight_opacity * 2.0).min(0.45)
            },
            corner_radius: cfg.corner_radius,
            is_dark,
        }
    }

    pub fn taskbar_surface_style(
        &self,
        state: TaskbarVisualState,
        is_dark: bool,
        edge: HighlightEdge,
    ) -> SurfaceStyle {
        let cfg = self.clamped();
        let profile = if !cfg.taskbar.per_state_profiles {
            cfg.taskbar.normal
        } else {
            match state {
                TaskbarVisualState::Desktop => cfg.taskbar.desktop,
                TaskbarVisualState::Normal => cfg.taskbar.normal,
                TaskbarVisualState::Maximized => cfg.taskbar.maximized,
                TaskbarVisualState::StartOrSearch => cfg.taskbar.start_or_search,
            }
        };
        let base = cfg.surface_style_for_theme(is_dark);
        SurfaceStyle {
            blur_radius: profile.blur_radius,
            tint: TintSpec {
                opacity: profile.tint_opacity,
                ..base.tint
            }
            .clamped(),
            noise_intensity: profile.noise_intensity,
            highlight_edge: if cfg.highlight_enabled {
                edge
            } else {
                HighlightEdge::None
            },
            highlight_opacity: if !cfg.highlight_enabled {
                0.0
            } else if is_dark {
                profile.highlight_opacity
            } else {
                (profile.highlight_opacity * 1.8).min(0.45)
            },
            corner_radius: 0.0,
            ..base
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SurfaceStyle {
    pub blur_radius: f32,
    pub saturation: f32,
    pub color_scale: f32,
    pub luminosity_lift: f32,
    pub tint: TintSpec,
    pub noise_pattern: NoisePattern,
    pub noise_intensity: f32,
    pub highlight_edge: HighlightEdge,
    pub highlight_opacity: f32,
    pub corner_radius: f32,
    pub is_dark: bool,
}

impl Default for SurfaceStyle {
    fn default() -> Self {
        GlassConfig::default().surface_style_for_theme(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_config_roundtrip_and_clamp() {
        let mut cfg = GlassConfig {
            mode: ExplorerBackdropMode::Glass,
            blur_radius: 120.0,
            noise_intensity: 0.9,
            saturation: -1.0,
            highlight_opacity: 0.8,
            ..Default::default()
        };
        cfg.dark_tint.opacity = 2.0;

        let clamped = cfg.clamped();
        assert_eq!(clamped.blur_radius, 60.0);
        assert_eq!(clamped.noise_intensity, 0.60);
        assert_eq!(clamped.saturation, 0.0);
        assert_eq!(clamped.highlight_opacity, 0.5);
        assert_eq!(clamped.dark_tint.opacity, 0.95);

        let json = serde_json::to_string(&clamped).expect("serialize");
        let parsed: GlassConfig = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(parsed, clamped);
    }

    #[test]
    fn test_config_corner_radius_default_clamp_and_roundtrip() {
        let mut cfg = GlassConfig::default();
        assert_eq!(cfg.corner_radius, 8.0);
        cfg.corner_radius = 99.0;
        let clamped = cfg.clamped();
        assert_eq!(clamped.corner_radius, 24.0);
        let style_dark = clamped.surface_style_for_theme(true);
        let style_light = clamped.surface_style_for_theme(false);
        assert_eq!(style_dark.corner_radius, 24.0);
        assert!(style_dark.is_dark);
        assert!(!style_light.is_dark);
    }

    #[test]
    fn test_taskbar_surface_style_all_states_and_themes() {
        let mut cfg = GlassConfig::default();
        assert!(!cfg.taskbar.per_state_profiles);
        for state in [
            TaskbarVisualState::Desktop,
            TaskbarVisualState::Normal,
            TaskbarVisualState::Maximized,
            TaskbarVisualState::StartOrSearch,
        ] {
            let unified = cfg.taskbar_surface_style(state, true, HighlightEdge::Top);
            assert_eq!(unified.blur_radius, cfg.taskbar.normal.blur_radius);
            assert_eq!(unified.tint.opacity, cfg.taskbar.normal.tint_opacity);
        }

        cfg.taskbar.per_state_profiles = true;
        for (state, profile) in [
            (TaskbarVisualState::Desktop, cfg.taskbar.desktop),
            (TaskbarVisualState::Normal, cfg.taskbar.normal),
            (TaskbarVisualState::Maximized, cfg.taskbar.maximized),
            (TaskbarVisualState::StartOrSearch, cfg.taskbar.start_or_search),
        ] {
            let dark = cfg.taskbar_surface_style(state, true, HighlightEdge::Top);
            assert_eq!(dark.corner_radius, 0.0);
            assert_eq!(dark.blur_radius, profile.blur_radius);
            assert_eq!(dark.tint.opacity, profile.tint_opacity);
            assert_eq!(dark.noise_intensity, profile.noise_intensity);
            assert_eq!(dark.highlight_edge, HighlightEdge::Top);
            assert_eq!(dark.highlight_opacity, profile.highlight_opacity);

            let light = cfg.taskbar_surface_style(state, false, HighlightEdge::Bottom);
            assert_eq!(light.corner_radius, 0.0);
            assert_eq!(light.highlight_edge, HighlightEdge::Bottom);
            assert!((light.highlight_opacity - (profile.highlight_opacity * 1.8).min(0.45)).abs() < 1e-5);
        }

        cfg.highlight_enabled = false;
        let no_hl = cfg.taskbar_surface_style(TaskbarVisualState::Normal, true, HighlightEdge::Left);
        assert_eq!(no_hl.highlight_edge, HighlightEdge::None);
        assert_eq!(no_hl.highlight_opacity, 0.0);
    }

    #[test]
    fn test_shell_surfaces_compat_and_flyout_style() {
        let legacy = r#"{"mode":"glass","blur_radius":30.0}"#;
        let decoded: GlassConfig = serde_json::from_str(legacy).expect("decode legacy");
        assert!(decoded.shell_surfaces.tray_overflow);
        assert!(decoded.shell_surfaces.start_menu);
        assert!(decoded.shell_surfaces.search);

        let mut cfg = decoded.clone();
        cfg.shell_surfaces.search = false;
        let json = serde_json::to_string(&cfg).expect("serialize");
        let parsed: GlassConfig = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(parsed.shell_surfaces, cfg.shell_surfaces);

        let flyout = cfg.shell_flyout_surface_style(true, 10.0);
        assert_eq!(flyout.corner_radius, 10.0);
        assert_eq!(flyout.blur_radius, cfg.blur_radius);
        assert!(flyout.is_dark);
    }
}
