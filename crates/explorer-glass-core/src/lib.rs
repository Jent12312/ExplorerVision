pub mod backdrop;
pub mod caption_overlay;
pub mod config;
pub mod geometry;
pub mod graphics;
pub mod noise;
pub mod surface;
pub mod wallpaper;

pub use backdrop::{
    collect_backdrop_diag_lines, compute_desktop_thumb_dest_and_rect, create_backdrop_provider,
    BackdropProvider, FrostedFallbackBackdrop, Win10SharedVisualBackdrop, Win11HostBackdrop,
};
pub use caption_overlay::{
    compute_caption_layout, CaptionButton, CaptionButtonsOverlay, CaptionLayout,
};
pub use config::{
    ExplorerBackdropMode, ExplorerGlassAreas, GlassConfig, HighlightEdge, NoisePattern,
    ShellSurfacesConfig, SurfaceStyle, TaskbarGlassConfig, TaskbarStateProfile, TaskbarVisualState,
    TintSpec,
};
pub use geometry::{
    build_exclude_list, clamp_roi_clip, collect_above_visible_hwnds, compute_backdrop_offset,
    compute_below_window_signature, compute_below_window_signature_for_rect,
    compute_local_frame_rgn_rect, effective_corner_radius_px, is_thread_per_monitor_v2,
    noise_surface_bucket, rects_intersect, DpiContextGuard,
};
pub use graphics::{is_device_lost, GlassError, GlassGraphicsContext, SHARED_NOISE_TILE_DIM};
pub use noise::{generate_blue_noise_tile, NoiseTile};
pub use surface::{
    disable_target_per_pixel_alpha, enable_target_per_pixel_alpha, enable_taskbar_transparent_accent,
    restore_taskbar_native_accent, GlassSurface, TargetTransparencyMode,
};
pub use wallpaper::{
    collect_wallpaper_diag_lines, find_live_wallpaper_workerw, find_live_wallpaper_workerws,
    resolve_cached_wallpaper_for_rect, CachedWallpaper, LiveWallpaperHost,
};
