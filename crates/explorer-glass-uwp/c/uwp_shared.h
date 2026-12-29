#pragma once
#include <stdint.h>
#include <stddef.h>

#define GLASS_UWP_SHM_MAGIC       0x31554745u /* "EGU1" */
#define GLASS_UWP_SHM_VERSION     2u
#define GLASS_UWP_TARGET_START    1u
#define GLASS_UWP_TARGET_SEARCH   2u
#define GLASS_UWP_CLIP_APPLIED    1u
#define GLASS_UWP_CLIP_FAILED     2u

#pragma pack(push, 1)
typedef struct GlassUwpSurfaceReport {
    volatile uint64_t seq;
    uint64_t core_hwnd;
    uint32_t pid;
    uint32_t visible;
    int32_t  left;
    int32_t  top;
    int32_t  right;
    int32_t  bottom;
    uint32_t clip_flags;
    uint32_t clipped_radius_tenths;
} GlassUwpSurfaceReport;

typedef struct GlassUwpSharedConfig {
    uint32_t magic;
    uint32_t version;
    volatile uint64_t seq;
    uint8_t  enabled_global;
    uint8_t  enabled_start;
    uint8_t  enabled_search;
    uint8_t  kill_switch;
    uint8_t  is_dark;
    uint8_t  noise_pattern;
    uint8_t  highlight_enabled;
    uint8_t  dwm_use_unit_scale;
    uint32_t dwm_update_flags;
    float    blur_radius;
    float    saturation;
    float    noise_intensity;
    float    highlight_opacity;
    float    corner_radius;
    uint8_t  tint_r;
    uint8_t  tint_g;
    uint8_t  tint_b;
    uint8_t  _pad0;
    float    tint_opacity;
    uint8_t  diag_enabled;
    uint8_t  _hdr_pad[7];
    GlassUwpSurfaceReport start_report;
    GlassUwpSurfaceReport search_report;
    uint8_t  _legacy[64]; /* reserved for v2 binary compatibility */
    volatile uint64_t start_backdrop;
    volatile uint64_t search_backdrop; /* 0 = unavailable, UINT64_MAX = explicitly suppressed */
    uint8_t  _reserved[16];
} GlassUwpSharedConfig;
#pragma pack(pop)

typedef char glass_uwp_rep_must_be_48_bytes[(sizeof(GlassUwpSurfaceReport) == 48) ? 1 : -1];
static_assert(offsetof(GlassUwpSurfaceReport, clip_flags) == 40, "clip_flags offset");
static_assert(offsetof(GlassUwpSurfaceReport, clipped_radius_tenths) == 44, "clipped_radius_tenths offset");
static_assert(offsetof(GlassUwpSharedConfig, diag_enabled) == 56, "diag_enabled offset");
static_assert(offsetof(GlassUwpSharedConfig, start_backdrop) == 224, "start backdrop offset");
static_assert(offsetof(GlassUwpSharedConfig, search_backdrop) == 232, "search backdrop offset");
typedef char glass_uwp_cfg_must_be_256_bytes[(sizeof(GlassUwpSharedConfig) == 256) ? 1 : -1];

typedef struct GlassUwpInitParams {
    uint64_t shm_handle;
    uint64_t event_handle;
    uint32_t target_kind; /* 1 = Start Menu, 2 = Search */
    uint32_t _pad;
} GlassUwpInitParams;
