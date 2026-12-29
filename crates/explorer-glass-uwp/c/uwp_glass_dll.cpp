#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <dwmapi.h>
#include <roapi.h>
#include <winstring.h>
#include <windows.ui.xaml.h>
#include <windows.ui.xaml.media.h>
#include <windows.ui.xaml.controls.h>
#include <windows.ui.xaml.shapes.h>
#include <windows.ui.xaml.hosting.h>
#include <windows.ui.composition.h>
#include <stdint.h>
#include <stddef.h>
#include <string.h>
#include "uwp_shared.h"

#pragma comment(lib, "kernel32.lib")
#pragma comment(lib, "user32.lib")
#pragma comment(lib, "dwmapi.lib")
#pragma comment(lib, "ole32.lib")

using namespace ABI::Windows::Foundation;
using namespace ABI::Windows::UI;
using namespace ABI::Windows::UI::Xaml;
using namespace ABI::Windows::UI::Xaml::Media;
using namespace ABI::Windows::UI::Xaml::Controls;
using namespace ABI::Windows::UI::Xaml::Shapes;
namespace Wuc = ABI::Windows::UI::Composition;
namespace Wuxh = ABI::Windows::UI::Xaml::Hosting;

/* ---- Undocumented Win10 XAML Window transparency interface (Windows.UI.Xaml.dll) ---- */
MIDL_INTERFACE("06636c29-5a17-458d-8ea2-2422d997a922")
IXamlSourceTransparency : public IInspectable
{
public:
    virtual HRESULT STDMETHODCALLTYPE get_IsBackgroundTransparent(boolean *value) = 0;
    virtual HRESULT STDMETHODCALLTYPE put_IsBackgroundTransparent(boolean value) = 0;
};

/* ---- Undocumented WCA Accent API ---- */
typedef struct _ACCENT_POLICY {
    DWORD AccentState;
    DWORD AccentFlags;
    DWORD GradientColor;
    DWORD AnimationId;
} ACCENT_POLICY;

typedef struct _WINDOWCOMPOSITIONATTRIBDATA {
    DWORD  Attrib;
    PVOID  pvData;
    SIZE_T cbData;
} WINDOWCOMPOSITIONATTRIBDATA;

#define WCA_ACCENT_POLICY                 19u
#define ACCENT_DISABLED                   0u

typedef BOOL (WINAPI *PFN_SetWindowCompositionAttribute)(HWND, WINDOWCOMPOSITIONATTRIBDATA *);
typedef UINT (WINAPI *PFN_GetDpiForWindow)(HWND);

/* ---- Dynamic combase.dll WinRT entry points ---- */
typedef HRESULT (WINAPI *PFN_RoGetActivationFactory)(HSTRING, REFIID, void **);
typedef HRESULT (WINAPI *PFN_RoActivateInstance)(HSTRING, IInspectable **);
typedef HRESULT (WINAPI *PFN_WindowsCreateStringReference)(PCWSTR, UINT32, HSTRING_HEADER *, HSTRING *);
typedef HRESULT (WINAPI *PFN_WindowsDeleteString)(HSTRING);
typedef PCWSTR  (WINAPI *PFN_WindowsGetStringRawBuffer)(HSTRING, UINT32 *);

/* ---- Saved XAML brushes ---- */
enum BrushSlotKind {
    SLOT_PANEL   = 1,
    SLOT_BORDER  = 2,
    SLOT_CONTROL = 3,
    SLOT_SHAPE   = 4
};

struct SavedBrushEntry {
    IUnknown *elem;
    int       slot;
    IBrush   *orig_brush;
};

#define MAX_SAVED_BRUSHES  256
#define MAX_WALK_NODES     1200
#define MAX_WALK_DEPTH     40

/* ---- Globals ---- */
static volatile LONG g_initialized = 0;
static volatile LONG g_target_kind = 0; /* 1=Start, 2=Search */
static HANDLE g_shm_handle = NULL;
static HANDLE g_event_handle = NULL;
static GlassUwpSharedConfig *g_shm_rw = NULL;
static const GlassUwpSharedConfig *g_shm_view = NULL;
static BOOL g_shm_writable = FALSE;
static SRWLOCK g_report_lock = SRWLOCK_INIT;
static uint64_t g_report_seq = 0;

static PFN_SetWindowCompositionAttribute g_fn_set_wca = NULL;
static PFN_GetDpiForWindow g_fn_get_dpi = NULL;
static PFN_RoGetActivationFactory g_fn_ro_get_factory = NULL;
static PFN_RoActivateInstance g_fn_ro_activate = NULL;
static PFN_WindowsCreateStringReference g_fn_win_str_ref = NULL;
static PFN_WindowsDeleteString g_fn_win_del_str = NULL;
static PFN_WindowsGetStringRawBuffer g_fn_win_str_buf = NULL;

static UINT g_sync_msg = 0;
static HHOOK g_getmsg_hook = NULL;
static DWORD g_hooked_tid = 0;
static HWND g_last_wca_hwnd = NULL;
static LONG g_last_wca_state = -1;
static volatile LONG g_cfg_active = 0;
static volatile LONG g_cfg_is_dark = 1;
static volatile LONG g_cfg_corner_radius_tenths = 0;
static volatile LONG g_force_xaml_sync = 1;

/* UI-thread-only state */
static IBrush *g_transparent_brush = NULL;
static IBrush *g_nav_veil_brush = NULL;
static LONG g_nav_veil_is_dark = -1;
static SavedBrushEntry g_saved_brushes[MAX_SAVED_BRUSHES];
static int g_saved_brush_count = 0;
static DWORD g_last_ui_sync_tick = 0;
static BOOL g_ui_in_sync = FALSE;
static BOOL g_ui_was_active = FALSE;
static Wuc::IVisual *g_clipped_visual = NULL;
static LONG g_clip_w_tenths = 0;
static LONG g_clip_h_tenths = 0;
static LONG g_clip_r_tenths = 0;

/* Diagnostics */
static volatile LONG g_last_wca_ret = -1;
static volatile LONG g_last_wca_err = 0;
static volatile LONG g_last_ready = 0;
static volatile LONG g_last_xaml_nodes = 0;
static volatile LONG g_last_cleared_brushes = 0;
static volatile LONG g_total_cleared_brushes = 0;
static volatile LONG g_last_panel_l = 0;
static volatile LONG g_last_panel_t = 0;
static volatile LONG g_last_panel_r = 0;
static volatile LONG g_last_panel_b = 0;
static volatile LONG g_last_win_hr = 0;
static volatile LONG g_last_ui_syncs = 0;
static volatile LONG g_last_used_frame = 0;
static volatile LONG g_last_up_steps = 0;
static volatile LONG g_last_xst_hr = 0;
static volatile LONG g_last_xst_was = -1;
static volatile LONG g_last_xst_now = -1;
static volatile LONG g_last_clip_flags = 0;
static volatile LONG g_last_clip_r_tenths = 0;
static volatile LONG g_last_clip_hr = 0;
static BOOL g_has_orig_xst = FALSE;
static boolean g_orig_xst_transparent = FALSE;

static int wcscase_eq(const wchar_t *a, const wchar_t *b) {
    if (!a || !b) return 0;
    while (*a && *b) {
        wchar_t ca = (*a >= L'A' && *a <= L'Z') ? (*a + 32) : *a;
        wchar_t cb = (*b >= L'A' && *b <= L'Z') ? (*b + 32) : *b;
        if (ca != cb) return 0;
        a++;
        b++;
    }
    return (*a == 0 && *b == 0);
}

static int wcs_contains_ascii_icase(const wchar_t *haystack, const char *needle) {
    if (!haystack || !needle || !*needle) return 0;
    size_t nlen = strlen(needle);
    for (const wchar_t *p = haystack; *p; p++) {
        size_t i = 0;
        while (i < nlen && p[i]) {
            wchar_t cw = p[i];
            if (cw >= L'A' && cw <= L'Z') cw += 32;
            char cn = needle[i];
            if (cn >= 'A' && cn <= 'Z') cn += 32;
            if (cw != (wchar_t)(unsigned char)cn) break;
            i++;
        }
        if (i == nlen) return 1;
    }
    return 0;
}

static BOOL ensure_runtime_apis(void) {
    if (!g_fn_set_wca) {
        HMODULE h_u32 = GetModuleHandleW(L"user32.dll");
        if (h_u32) {
            g_fn_set_wca = (PFN_SetWindowCompositionAttribute)GetProcAddress(
                h_u32, "SetWindowCompositionAttribute");
            g_fn_get_dpi = (PFN_GetDpiForWindow)GetProcAddress(
                h_u32, "GetDpiForWindow");
        }
    }
    if (!g_fn_ro_get_factory) {
        HMODULE h_cb = GetModuleHandleW(L"combase.dll");
        if (h_cb) {
            g_fn_ro_get_factory = (PFN_RoGetActivationFactory)GetProcAddress(
                h_cb, "RoGetActivationFactory");
            g_fn_ro_activate = (PFN_RoActivateInstance)GetProcAddress(
                h_cb, "RoActivateInstance");
            g_fn_win_str_ref = (PFN_WindowsCreateStringReference)GetProcAddress(
                h_cb, "WindowsCreateStringReference");
            g_fn_win_del_str = (PFN_WindowsDeleteString)GetProcAddress(
                h_cb, "WindowsDeleteString");
            g_fn_win_str_buf = (PFN_WindowsGetStringRawBuffer)GetProcAddress(
                h_cb, "WindowsGetStringRawBuffer");
        }
    }
    return (g_fn_ro_get_factory && g_fn_ro_activate && g_fn_win_str_ref && g_fn_win_del_str && g_fn_win_str_buf);
}

static BOOL read_config_seqlock(GlassUwpSharedConfig *out) {
    if (!g_shm_view) return FALSE;
    __try {
        for (int attempt = 0; attempt < 6; attempt++) {
            /* Plain aligned 64-bit load on x86-64 (safe even on FILE_MAP_READ). */
            uint64_t s1 = g_shm_view->seq;
            MemoryBarrier();
            if (s1 == 0 || (s1 & 1u) != 0) {
                YieldProcessor();
                continue;
            }
            GlassUwpSharedConfig tmp;
            memcpy(&tmp, g_shm_view, sizeof(tmp));
            MemoryBarrier();
            uint64_t s2 = g_shm_view->seq;
            if (s1 == s2 && tmp.magic == GLASS_UWP_SHM_MAGIC && tmp.version == GLASS_UWP_SHM_VERSION) {
                *out = tmp;
                return TRUE;
            }
        }
    } __except (EXCEPTION_EXECUTE_HANDLER) {
        return FALSE;
    }
    return FALSE;
}

static void publish_surface_report(
    HWND core,
    BOOL visible,
    const RECT *panel_rc,
    uint32_t clip_flags,
    uint32_t clipped_radius_tenths
) {
    if (!g_shm_rw || !g_shm_writable) return;
    // The visibility worker and XAML thread must never interleave seqlock writes.
    if (!TryAcquireSRWLockExclusive(&g_report_lock)) return;
    __try {
        GlassUwpSurfaceReport *slot = (g_target_kind == GLASS_UWP_TARGET_START)
            ? &g_shm_rw->start_report
            : &g_shm_rw->search_report;
        g_report_seq++;
        uint64_t odd = g_report_seq * 2u - 1u;
        uint64_t even = g_report_seq * 2u;
        slot->seq = odd;
        MemoryBarrier();
        slot->core_hwnd = (uint64_t)(uintptr_t)core;
        slot->pid = GetCurrentProcessId();
        slot->visible = visible ? 1u : 0u;
        if (visible && panel_rc) {
            slot->left = (int32_t)panel_rc->left;
            slot->top = (int32_t)panel_rc->top;
            slot->right = (int32_t)panel_rc->right;
            slot->bottom = (int32_t)panel_rc->bottom;
            slot->clip_flags = clip_flags;
            slot->clipped_radius_tenths = clipped_radius_tenths;
        } else {
            slot->left = 0;
            slot->top = 0;
            slot->right = 0;
            slot->bottom = 0;
            slot->clip_flags = 0;
            slot->clipped_radius_tenths = 0;
        }
        MemoryBarrier();
        slot->seq = even;
    } __except (EXCEPTION_EXECUTE_HANDLER) {
    }
    ReleaseSRWLockExclusive(&g_report_lock);
}

static BOOL is_window_cloaked(HWND hwnd);

static BOOL has_live_backdrop(HWND core) {
    if (!g_shm_rw || !core) return FALSE;
    BOOL start = g_target_kind == GLASS_UWP_TARGET_START;
    const GlassUwpSurfaceReport *report = start ? &g_shm_rw->start_report : &g_shm_rw->search_report;
    HWND backdrop = (HWND)(uintptr_t)(start ? g_shm_rw->start_backdrop : g_shm_rw->search_backdrop);
    MemoryBarrier();
    if (!backdrop || (uintptr_t)backdrop == UINTPTR_MAX || report->pid != GetCurrentProcessId()
        || report->core_hwnd != (uint64_t)(uintptr_t)core || !IsWindowVisible(backdrop)
        || is_window_cloaked(backdrop)) return FALSE;
    if (!start) {
        // Only clear the Search panel once we cover its entire CoreWindow.
        // Start uses a smaller measured XAML frame.
        RECT panel, host;
        if (!GetWindowRect(core, &panel) || !GetWindowRect(backdrop, &host)
            || !EqualRect(&panel, &host)) return FALSE;
    }
    wchar_t cls[64];
    return GetClassNameW(backdrop, cls, 64) > 0 && wcscase_eq(cls, L"ExplorerGlassBackdropHost");
}

static BOOL is_target_enabled(const GlassUwpSharedConfig *c) {
    if (!c->enabled_global || c->kill_switch) return FALSE;
    if (g_target_kind == GLASS_UWP_TARGET_START) return c->enabled_start != 0;
    if (g_target_kind == GLASS_UWP_TARGET_SEARCH) return c->enabled_search != 0;
    return FALSE;
}

static BOOL is_window_cloaked(HWND hwnd) {
    DWORD cloaked = 0;
    if (SUCCEEDED(DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, &cloaked, sizeof(cloaked)))) {
        return cloaked != 0;
    }
    return FALSE;
}

/* ---- Find best visible CoreWindow belonging to current UWP process ---- */
typedef struct _FIND_CORE_CTX {
    DWORD pid;
    int count;
    HWND fallback;
    HWND best_visible;
    int64_t best_area;
} FIND_CORE_CTX;

static BOOL CALLBACK enum_find_core_proc(HWND hwnd, LPARAM lparam) {
    FIND_CORE_CTX *ctx = (FIND_CORE_CTX *)lparam;
    DWORD pid = 0;
    GetWindowThreadProcessId(hwnd, &pid);
    if (pid != ctx->pid) return TRUE;
    wchar_t cls[64];
    int len = GetClassNameW(hwnd, cls, 64);
    if (len > 0 && wcscase_eq(cls, L"Windows.UI.Core.CoreWindow")) {
        ctx->count++;
        if (!ctx->fallback) {
            ctx->fallback = hwnd;
        }
        if (IsWindowVisible(hwnd) && !is_window_cloaked(hwnd)) {
            RECT rc;
            if (GetWindowRect(hwnd, &rc)) {
                int64_t w = (int64_t)(rc.right - rc.left);
                int64_t h = (int64_t)(rc.bottom - rc.top);
                if (w > 50 && h > 50) {
                    int64_t area = w * h;
                    if (area > ctx->best_area) {
                        ctx->best_area = area;
                        ctx->best_visible = hwnd;
                    }
                }
            }
        }
    }
    return TRUE;
}

static HWND find_process_core_window(int *out_count) {
    FIND_CORE_CTX ctx;
    ctx.pid = GetCurrentProcessId();
    ctx.count = 0;
    ctx.fallback = NULL;
    ctx.best_visible = NULL;
    ctx.best_area = 0;
    EnumWindows(enum_find_core_proc, (LPARAM)&ctx);
    if (out_count) *out_count = ctx.count;
    return ctx.best_visible ? ctx.best_visible : ctx.fallback;
}

static void apply_wca_policy(HWND hwnd, DWORD state, DWORD flags, DWORD abgr) {
    PFN_SetWindowCompositionAttribute fn = g_fn_set_wca;
    if (!hwnd || !IsWindow(hwnd) || !fn) return;
    ACCENT_POLICY pol;
    pol.AccentState = state;
    pol.AccentFlags = flags;
    pol.GradientColor = abgr;
    pol.AnimationId = 0;
    WINDOWCOMPOSITIONATTRIBDATA data;
    data.Attrib = WCA_ACCENT_POLICY;
    data.pvData = &pol;
    data.cbData = sizeof(pol);
    __try {
        SetLastError(0);
        BOOL r = fn(hwnd, &data);
        InterlockedExchange(&g_last_wca_ret, r ? 1 : 0);
        InterlockedExchange(&g_last_wca_err, r ? 0 : (LONG)GetLastError());
    } __except (EXCEPTION_EXECUTE_HANDLER) {
        InterlockedExchange(&g_last_wca_ret, -2);
    }
}

static void write_uwp_diag(
    BOOL cfg_ok,
    BOOL active,
    HWND core,
    int core_count,
    BOOL visible,
    BOOL cloaked
) {
    __try {
        wchar_t path[MAX_PATH + 64];
        DWORD n = GetTempPathW(MAX_PATH, path);
        if (n == 0 || n >= MAX_PATH) return;
        const wchar_t *fname = L"uwp_glass_diag.txt";
        size_t flen = wcslen(fname);
        if (n + flen + 1 >= MAX_PATH + 64) return;
        memcpy(path + n, fname, (flen + 1) * sizeof(wchar_t));

        RECT rc = {0, 0, 0, 0};
        if (core && IsWindow(core)) {
            GetWindowRect(core, &rc);
        }

        char buf[1400];
        int len = wsprintfA(
            buf,
            "kind=%ld pid=%lu cfg_ok=%d shm_rw=%d active=%d dark=%ld core=0x%p count=%d vis=%d cloak=%d ready=%ld rect=%ld,%ld,%ld,%ld panel=%ld,%ld,%ld,%ld frame=%ld up=%ld xst_hr=0x%08lX xst=%ld->%ld clip=%ld clip_r=%ld clip_hr=0x%08lX wca=%ld state=%ld err=%ld win_hr=0x%08lX syncs=%ld xaml_nodes=%ld cleared=%ld tot_clr=%ld\r\n",
            (long)g_target_kind,
            (unsigned long)GetCurrentProcessId(),
            cfg_ok ? 1 : 0,
            g_shm_writable ? 1 : 0,
            active ? 1 : 0,
            (long)InterlockedCompareExchange(&g_cfg_is_dark, 0, 0),
            (void *)core,
            core_count,
            visible ? 1 : 0,
            cloaked ? 1 : 0,
            (long)InterlockedCompareExchange(&g_last_ready, 0, 0),
            (long)rc.left, (long)rc.top, (long)rc.right, (long)rc.bottom,
            (long)InterlockedCompareExchange(&g_last_panel_l, 0, 0),
            (long)InterlockedCompareExchange(&g_last_panel_t, 0, 0),
            (long)InterlockedCompareExchange(&g_last_panel_r, 0, 0),
            (long)InterlockedCompareExchange(&g_last_panel_b, 0, 0),
            (long)InterlockedCompareExchange(&g_last_used_frame, 0, 0),
            (long)InterlockedCompareExchange(&g_last_up_steps, 0, 0),
            (unsigned long)InterlockedCompareExchange(&g_last_xst_hr, 0, 0),
            (long)InterlockedCompareExchange(&g_last_xst_was, 0, 0),
            (long)InterlockedCompareExchange(&g_last_xst_now, 0, 0),
            (long)InterlockedCompareExchange(&g_last_clip_flags, 0, 0),
            (long)InterlockedCompareExchange(&g_last_clip_r_tenths, 0, 0),
            (unsigned long)InterlockedCompareExchange(&g_last_clip_hr, 0, 0),
            (long)InterlockedCompareExchange(&g_last_wca_ret, 0, 0),
            (long)g_last_wca_state,
            (long)InterlockedCompareExchange(&g_last_wca_err, 0, 0),
            (unsigned long)InterlockedCompareExchange(&g_last_win_hr, 0, 0),
            (long)InterlockedCompareExchange(&g_last_ui_syncs, 0, 0),
            (long)InterlockedCompareExchange(&g_last_xaml_nodes, 0, 0),
            (long)InterlockedCompareExchange(&g_last_cleared_brushes, 0, 0),
            (long)InterlockedCompareExchange(&g_total_cleared_brushes, 0, 0)
        );
        if (len <= 0) return;

        HANDLE h = CreateFileW(
            path,
            GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            NULL,
            CREATE_ALWAYS,
            FILE_ATTRIBUTE_NORMAL,
            NULL
        );
        if (h != INVALID_HANDLE_VALUE) {
            DWORD written = 0;
            WriteFile(h, buf, (DWORD)len, &written, NULL);
            CloseHandle(h);
        }
    } __except (EXCEPTION_EXECUTE_HANDLER) {
    }
}

/* ---- UI-thread WinRT XAML helpers ---- */
static BOOL make_hstr_ref(const wchar_t *str, HSTRING_HEADER *hdr, HSTRING *out) {
    if (!g_fn_win_str_ref || !str) return FALSE;
    UINT32 len = (UINT32)wcslen(str);
    return SUCCEEDED(g_fn_win_str_ref(str, len, hdr, out));
}

static BOOL ensure_ui_brushes(LONG is_dark) {
    HSTRING_HEADER hdr;
    HSTRING name = NULL;
    if (!g_transparent_brush) {
        if (!make_hstr_ref(L"Windows.UI.Xaml.Media.SolidColorBrush", &hdr, &name)) {
            return FALSE;
        }
        IInspectable *insp = NULL;
        HRESULT hr = g_fn_ro_activate(name, &insp);
        if (FAILED(hr) || !insp) return FALSE;

        ISolidColorBrush *solid = NULL;
        hr = insp->QueryInterface(__uuidof(ISolidColorBrush), (void **)&solid);
        if (SUCCEEDED(hr) && solid) {
            Color zero = {0, 0, 0, 0};
            solid->put_Color(zero);
            solid->Release();
        }
        IBrush *brush = NULL;
        hr = insp->QueryInterface(__uuidof(IBrush), (void **)&brush);
        insp->Release();
        if (SUCCEEDED(hr) && brush) {
            g_transparent_brush = brush;
        } else {
            return FALSE;
        }
    }

    if (!g_nav_veil_brush) {
        if (make_hstr_ref(L"Windows.UI.Xaml.Media.SolidColorBrush", &hdr, &name)) {
            IInspectable *insp = NULL;
            if (SUCCEEDED(g_fn_ro_activate(name, &insp)) && insp) {
                IBrush *brush = NULL;
                if (SUCCEEDED(insp->QueryInterface(__uuidof(IBrush), (void **)&brush)) && brush) {
                    g_nav_veil_brush = brush;
                    g_nav_veil_is_dark = -1;
                }
                insp->Release();
            }
        }
    }

    if (g_nav_veil_brush && g_nav_veil_is_dark != is_dark) {
        ISolidColorBrush *solid = NULL;
        if (SUCCEEDED(g_nav_veil_brush->QueryInterface(__uuidof(ISolidColorBrush), (void **)&solid)) && solid) {
            Color veil = is_dark ? Color{212, 22, 20, 28} : Color{224, 244, 245, 249};
            solid->put_Color(veil);
            solid->Release();
        }
        g_nav_veil_is_dark = is_dark;
    }

    return (g_transparent_brush != NULL);
}

static BOOL is_brush_already_saved(IUnknown *elem, int slot) {
    for (int i = 0; i < g_saved_brush_count; i++) {
        if (g_saved_brushes[i].elem == elem && g_saved_brushes[i].slot == slot) {
            return TRUE;
        }
    }
    return FALSE;
}

static void save_brush_entry(IUnknown *elem, int slot, IBrush *orig_brush) {
    if (!elem || !orig_brush) {
        if (orig_brush) orig_brush->Release();
        return;
    }
    if (is_brush_already_saved(elem, slot) || g_saved_brush_count >= MAX_SAVED_BRUSHES) {
        orig_brush->Release();
        return;
    }
    elem->AddRef();
    g_saved_brushes[g_saved_brush_count].elem = elem;
    g_saved_brushes[g_saved_brush_count].slot = slot;
    g_saved_brushes[g_saved_brush_count].orig_brush = orig_brush;
    g_saved_brush_count++;
}

static BOOL should_clear_brush(IBrush *brush, double w, double h, LONG is_dark) {
    if (!brush || brush == g_transparent_brush || brush == g_nav_veil_brush) return FALSE;

    ISolidColorBrush *solid = NULL;
    if (SUCCEEDED(brush->QueryInterface(__uuidof(ISolidColorBrush), (void **)&solid)) && solid) {
        Color c = {0, 0, 0, 0};
        HRESULT hr = solid->get_Color(&c);
        solid->Release();
        if (FAILED(hr) || c.A == 0) return FALSE;
        int mx = c.R > c.G ? c.R : c.G;
        if (c.B > mx) mx = c.B;
        int mn = c.R < c.G ? c.R : c.G;
        if (c.B < mn) mn = c.B;
        /* Preserve colored tiles, purple accents, and bright white search input box. */
        if ((mx - mn) > 30) return FALSE;
        return is_dark ? (mx <= 72) : (mn >= 205);
    }

    /* Non-solid brush (AcrylicBrush / XamlCompositionBrushBase): clear on major panel containers. */
    return (w >= 220.0 && h >= 150.0)
        || (h >= 240.0 && w >= 36.0)
        || (g_target_kind == GLASS_UWP_TARGET_SEARCH && w >= 300.0 && h >= 32.0);
}

static void restore_all_saved_ui(void) {
    __try {
        for (int i = 0; i < g_saved_brush_count; i++) {
            SavedBrushEntry *e = &g_saved_brushes[i];
            if (!e->elem) continue;
            if (e->slot == SLOT_PANEL) {
                IPanel *p = NULL;
                if (SUCCEEDED(e->elem->QueryInterface(__uuidof(IPanel), (void **)&p)) && p) {
                    p->put_Background(e->orig_brush);
                    p->Release();
                }
            } else if (e->slot == SLOT_BORDER) {
                IBorder *b = NULL;
                if (SUCCEEDED(e->elem->QueryInterface(__uuidof(IBorder), (void **)&b)) && b) {
                    b->put_Background(e->orig_brush);
                    b->Release();
                }
            } else if (e->slot == SLOT_CONTROL) {
                IControl *c = NULL;
                if (SUCCEEDED(e->elem->QueryInterface(__uuidof(IControl), (void **)&c)) && c) {
                    c->put_Background(e->orig_brush);
                    c->Release();
                }
            } else if (e->slot == SLOT_SHAPE) {
                IShape *s = NULL;
                if (SUCCEEDED(e->elem->QueryInterface(__uuidof(IShape), (void **)&s)) && s) {
                    s->put_Fill(e->orig_brush);
                    s->Release();
                }
            }
            if (e->orig_brush) e->orig_brush->Release();
            e->elem->Release();
            e->elem = NULL;
            e->orig_brush = NULL;
        }
        g_saved_brush_count = 0;
    } __except (EXCEPTION_EXECUTE_HANDLER) {
        g_saved_brush_count = 0;
    }
}

static void clear_composition_clip(void) {
    __try {
        if (g_clipped_visual) {
            g_clipped_visual->put_Clip(NULL);
            g_clipped_visual->Release();
            g_clipped_visual = NULL;
        }
    } __except (EXCEPTION_EXECUTE_HANDLER) {
        g_clipped_visual = NULL;
    }
    g_clip_w_tenths = 0;
    g_clip_h_tenths = 0;
    g_clip_r_tenths = 0;
    InterlockedExchange(&g_last_clip_flags, 0);
    InterlockedExchange(&g_last_clip_r_tenths, 0);
}

static BOOL apply_composition_rounded_clip(
    IUIElement *target_ui,
    float width_dip,
    float height_dip,
    float radius_dip,
    uint32_t *out_applied_r_tenths
) {
    if (out_applied_r_tenths) *out_applied_r_tenths = 0;
    if (!target_ui || width_dip <= 10.0f || height_dip <= 10.0f) {
        clear_composition_clip();
        return FALSE;
    }
    float max_r = (width_dip < height_dip ? width_dip : height_dip) * 0.5f;
    float eff_r = radius_dip < max_r ? radius_dip : max_r;
    if (eff_r <= 0.5f) {
        clear_composition_clip();
        return FALSE;
    }

    LONG w_t = (LONG)(width_dip * 10.0f + 0.5f);
    LONG h_t = (LONG)(height_dip * 10.0f + 0.5f);
    LONG r_t = (LONG)(eff_r * 10.0f + 0.5f);

    HSTRING_HEADER ecp_hdr;
    HSTRING ecp_cls = NULL;
    if (!make_hstr_ref(L"Windows.UI.Xaml.Hosting.ElementCompositionPreview", &ecp_hdr, &ecp_cls)) {
        return FALSE;
    }

    Wuxh::IElementCompositionPreviewStatics *ecp = NULL;
    HRESULT hr = g_fn_ro_get_factory(
        ecp_cls, __uuidof(Wuxh::IElementCompositionPreviewStatics), (void **)&ecp);
    if (FAILED(hr) || !ecp) {
        InterlockedExchange(&g_last_clip_hr, (LONG)hr);
        return FALSE;
    }

    Wuc::IVisual *visual = NULL;
    hr = ecp->GetElementVisual(target_ui, &visual);
    ecp->Release();
    if (FAILED(hr) || !visual) {
        InterlockedExchange(&g_last_clip_hr, (LONG)hr);
        return FALSE;
    }

    if (g_clipped_visual == visual
        && g_clip_w_tenths == w_t
        && g_clip_h_tenths == h_t
        && g_clip_r_tenths == r_t) {
        visual->Release();
        if (out_applied_r_tenths) *out_applied_r_tenths = (uint32_t)r_t;
        return TRUE;
    }

    if (g_clipped_visual && g_clipped_visual != visual) {
        g_clipped_visual->put_Clip(NULL);
        g_clipped_visual->Release();
        g_clipped_visual = NULL;
        g_clip_w_tenths = 0;
        g_clip_h_tenths = 0;
        g_clip_r_tenths = 0;
    }

    BOOL applied = FALSE;
    Wuc::ICompositionObject *comp_obj = NULL;
    hr = visual->QueryInterface(__uuidof(Wuc::ICompositionObject), (void **)&comp_obj);
    if (SUCCEEDED(hr) && comp_obj) {
        Wuc::ICompositor *compositor = NULL;
        hr = comp_obj->get_Compositor(&compositor);
        if (SUCCEEDED(hr) && compositor) {
            Wuc::ICompositor5 *comp5 = NULL;
            Wuc::ICompositor6 *comp6 = NULL;
            HRESULT hr5 = compositor->QueryInterface(__uuidof(Wuc::ICompositor5), (void **)&comp5);
            HRESULT hr6 = compositor->QueryInterface(__uuidof(Wuc::ICompositor6), (void **)&comp6);
            hr = FAILED(hr5) ? hr5 : hr6;
            if (SUCCEEDED(hr5) && comp5 && SUCCEEDED(hr6) && comp6) {
                Wuc::ICompositionRoundedRectangleGeometry *rrect = NULL;
                hr = comp5->CreateRoundedRectangleGeometry(&rrect);
                if (SUCCEEDED(hr) && rrect) {
                    ABI::Windows::Foundation::Numerics::Vector2 off = {0.0f, 0.0f};
                    ABI::Windows::Foundation::Numerics::Vector2 sz = {width_dip, height_dip};
                    ABI::Windows::Foundation::Numerics::Vector2 cr = {eff_r, eff_r};
                    hr = rrect->put_Offset(off);
                    if (SUCCEEDED(hr)) hr = rrect->put_Size(sz);
                    if (SUCCEEDED(hr)) hr = rrect->put_CornerRadius(cr);

                    Wuc::ICompositionGeometry *geom = NULL;
                    if (SUCCEEDED(hr)) {
                        hr = rrect->QueryInterface(__uuidof(Wuc::ICompositionGeometry), (void **)&geom);
                    }
                    if (SUCCEEDED(hr) && geom) {
                        Wuc::ICompositionGeometricClip *geo_clip = NULL;
                        hr = comp6->CreateGeometricClipWithGeometry(geom, &geo_clip);
                        if (SUCCEEDED(hr) && geo_clip) {
                            Wuc::ICompositionClip *clip = NULL;
                            hr = geo_clip->QueryInterface(__uuidof(Wuc::ICompositionClip), (void **)&clip);
                            if (SUCCEEDED(hr) && clip) {
                                hr = visual->put_Clip(clip);
                                if (SUCCEEDED(hr)) {
                                    applied = TRUE;
                                }
                                clip->Release();
                            }
                            geo_clip->Release();
                        }
                        geom->Release();
                    }
                    rrect->Release();
                }
            }
            if (comp6) comp6->Release();
            if (comp5) comp5->Release();
            compositor->Release();
        }
        comp_obj->Release();
    }

    InterlockedExchange(&g_last_clip_hr, (LONG)hr);
    if (applied) {
        if (g_clipped_visual != visual) {
            g_clipped_visual = visual;
        } else {
            visual->Release();
        }
        g_clip_w_tenths = w_t;
        g_clip_h_tenths = h_t;
        g_clip_r_tenths = r_t;
        if (out_applied_r_tenths) *out_applied_r_tenths = (uint32_t)r_t;
        return TRUE;
    }

    visual->Release();
    /* Clear any stale previously-applied clip so the fallback square backdrop stays aligned. */
    clear_composition_clip();
    if (out_applied_r_tenths) *out_applied_r_tenths = 0;
    return FALSE;
}

static void try_clear_slot(
    IUnknown *node_unk,
    int slot,
    IBrush *target_brush,
    double w,
    double h,
    LONG is_dark,
    LONG *cleared_count
) {
    if (!target_brush) return;
    IBrush *orig_brush = NULL;
    if (slot == SLOT_PANEL) {
        IPanel *p = NULL;
        if (SUCCEEDED(node_unk->QueryInterface(__uuidof(IPanel), (void **)&p)) && p) {
            if (SUCCEEDED(p->get_Background(&orig_brush)) && orig_brush) {
                if ((orig_brush == g_transparent_brush && target_brush == g_nav_veil_brush)
                    || (orig_brush == g_nav_veil_brush && target_brush == g_transparent_brush)) {
                    p->put_Background(target_brush);
                } else if (should_clear_brush(orig_brush, w, h, is_dark)) {
                    save_brush_entry(node_unk, slot, orig_brush);
                    p->put_Background(target_brush);
                    (*cleared_count)++;
                    InterlockedIncrement(&g_total_cleared_brushes);
                    orig_brush = NULL;
                }
            }
            if (orig_brush) orig_brush->Release();
            p->Release();
        }
    } else if (slot == SLOT_BORDER) {
        IBorder *b = NULL;
        if (SUCCEEDED(node_unk->QueryInterface(__uuidof(IBorder), (void **)&b)) && b) {
            if (SUCCEEDED(b->get_Background(&orig_brush)) && orig_brush) {
                if ((orig_brush == g_transparent_brush && target_brush == g_nav_veil_brush)
                    || (orig_brush == g_nav_veil_brush && target_brush == g_transparent_brush)) {
                    b->put_Background(target_brush);
                } else if (should_clear_brush(orig_brush, w, h, is_dark)) {
                    save_brush_entry(node_unk, slot, orig_brush);
                    b->put_Background(target_brush);
                    (*cleared_count)++;
                    InterlockedIncrement(&g_total_cleared_brushes);
                    orig_brush = NULL;
                }
            }
            if (orig_brush) orig_brush->Release();
            b->Release();
        }
    } else if (slot == SLOT_CONTROL) {
        IControl *c = NULL;
        if (SUCCEEDED(node_unk->QueryInterface(__uuidof(IControl), (void **)&c)) && c) {
            if (SUCCEEDED(c->get_Background(&orig_brush)) && orig_brush) {
                if ((orig_brush == g_transparent_brush && target_brush == g_nav_veil_brush)
                    || (orig_brush == g_nav_veil_brush && target_brush == g_transparent_brush)) {
                    c->put_Background(target_brush);
                } else if (should_clear_brush(orig_brush, w, h, is_dark)) {
                    save_brush_entry(node_unk, slot, orig_brush);
                    c->put_Background(target_brush);
                    (*cleared_count)++;
                    InterlockedIncrement(&g_total_cleared_brushes);
                    orig_brush = NULL;
                }
            }
            if (orig_brush) orig_brush->Release();
            c->Release();
        }
    } else if (slot == SLOT_SHAPE) {
        IShape *s = NULL;
        if (SUCCEEDED(node_unk->QueryInterface(__uuidof(IShape), (void **)&s)) && s) {
            if (SUCCEEDED(s->get_Fill(&orig_brush)) && orig_brush) {
                if ((orig_brush == g_transparent_brush && target_brush == g_nav_veil_brush)
                    || (orig_brush == g_nav_veil_brush && target_brush == g_transparent_brush)) {
                    s->put_Fill(target_brush);
                } else if (should_clear_brush(orig_brush, w, h, is_dark)) {
                    save_brush_entry(node_unk, slot, orig_brush);
                    s->put_Fill(target_brush);
                    (*cleared_count)++;
                    InterlockedIncrement(&g_total_cleared_brushes);
                    orig_brush = NULL;
                }
            }
            if (orig_brush) orig_brush->Release();
            s->Release();
        }
    }
}

struct WalkCtx {
    IVisualTreeHelperStatics *vth;
    IUIElement *root_ui;
    double core_dip_w;
    double core_dip_h;
    LONG is_dark;
    LONG nodes;
    LONG cleared;
    BOOL can_clear;
    BOOL found_start_frame;
    Rect start_frame_dip;
    IUIElement *start_frame_ui;
    float start_frame_local_w;
    float start_frame_local_h;
    BOOL found_best_fallback;
    double best_fallback_area;
    Rect best_fallback_dip;
    IUIElement *fallback_ui;
    float fallback_local_w;
    float fallback_local_h;
};

static void compute_dip_bounds(IUIElement *elem_ui, IUIElement *root_ui, double w, double h, Rect *out_rc, BOOL *out_ok) {
    *out_ok = FALSE;
    if (!elem_ui || !root_ui || w <= 0.0 || h <= 0.0) return;
    IGeneralTransform *gt = NULL;
    if (SUCCEEDED(elem_ui->TransformToVisual(root_ui, &gt)) && gt) {
        Rect local = {0.0f, 0.0f, (float)w, (float)h};
        Rect res = {0, 0, 0, 0};
        if (SUCCEEDED(gt->TransformBounds(local, &res))) {
            *out_rc = res;
            *out_ok = (res.Width > 10.0f && res.Height > 10.0f);
        }
        gt->Release();
    }
}

static void walk_visual_tree(IDependencyObject *node, int depth, BOOL in_nav_pane, WalkCtx *ctx) {
    if (!node || depth > MAX_WALK_DEPTH || ctx->nodes >= MAX_WALK_NODES) return;
    ctx->nodes++;

    IUIElement *ui = NULL;
    if (SUCCEEDED(node->QueryInterface(__uuidof(IUIElement), (void **)&ui)) && ui) {
        Visibility vis = Visibility_Visible;
        if (SUCCEEDED(ui->get_Visibility(&vis)) && vis != Visibility_Visible) {
            ui->Release();
            return;
        }
    }

    double w = 0.0, h = 0.0;
    IFrameworkElement *fe = NULL;
    if (SUCCEEDED(node->QueryInterface(__uuidof(IFrameworkElement), (void **)&fe)) && fe) {
        fe->get_ActualWidth(&w);
        fe->get_ActualHeight(&h);
    }

    BOOL node_in_nav = in_nav_pane;
    BOOL is_start_frame = FALSE;
    if (g_target_kind == GLASS_UWP_TARGET_START) {
        IInspectable *insp = NULL;
        if (SUCCEEDED(node->QueryInterface(__uuidof(IInspectable), (void **)&insp)) && insp) {
            HSTRING rc_name = NULL;
            if (SUCCEEDED(insp->GetRuntimeClassName(&rc_name)) && rc_name) {
                UINT32 rlen = 0;
                PCWSTR raw = g_fn_win_str_buf(rc_name, &rlen);
                if (raw) {
                    if (wcs_contains_ascii_icase(raw, "StartSizingFrame")) {
                        is_start_frame = TRUE;
                    }
                    if (!node_in_nav
                        && (wcs_contains_ascii_icase(raw, "NavigationPane")
                            || wcs_contains_ascii_icase(raw, "Hamburger")
                            || wcs_contains_ascii_icase(raw, "PaneRoot"))) {
                        node_in_nav = TRUE;
                    }
                }
                g_fn_win_del_str(rc_name);
            }
            insp->Release();
        }
        if (fe && (!is_start_frame || !node_in_nav)) {
            HSTRING el_name = NULL;
            if (SUCCEEDED(fe->get_Name(&el_name)) && el_name) {
                UINT32 nlen = 0;
                PCWSTR raw = g_fn_win_str_buf(el_name, &nlen);
                if (raw) {
                    if (!is_start_frame && wcs_contains_ascii_icase(raw, "StartSizingFrame")) {
                        is_start_frame = TRUE;
                    }
                    if (!node_in_nav
                        && (wcs_contains_ascii_icase(raw, "NavigationPane")
                            || wcs_contains_ascii_icase(raw, "Hamburger")
                            || wcs_contains_ascii_icase(raw, "PaneRoot"))) {
                        node_in_nav = TRUE;
                    }
                }
                g_fn_win_del_str(el_name);
            }
        }
    }

    /* Detect Start Menu StartSizingFrame bounds */
    if (g_target_kind == GLASS_UWP_TARGET_START && ui && w >= 200.0 && h >= 200.0) {
        if (is_start_frame && !ctx->found_start_frame) {
            Rect dip_rc;
            BOOL ok = FALSE;
            compute_dip_bounds(ui, ctx->root_ui, w, h, &dip_rc, &ok);
            if (ok) {
                ctx->found_start_frame = TRUE;
                ctx->start_frame_dip = dip_rc;
                if (ctx->start_frame_ui) ctx->start_frame_ui->Release();
                ui->AddRef();
                ctx->start_frame_ui = ui;
                ctx->start_frame_local_w = (float)w;
                ctx->start_frame_local_h = (float)h;
            }
        } else if (!ctx->found_start_frame
                   && w >= 220.0 && h >= 240.0
                   && (w < ctx->core_dip_w - 32.0 || h < ctx->core_dip_h - 32.0)) {
            double area = w * h;
            if (area > ctx->best_fallback_area) {
                Rect dip_rc;
                BOOL ok = FALSE;
                compute_dip_bounds(ui, ctx->root_ui, w, h, &dip_rc, &ok);
                if (ok) {
                    ctx->found_best_fallback = TRUE;
                    ctx->best_fallback_area = area;
                    ctx->best_fallback_dip = dip_rc;
                    if (ctx->fallback_ui) ctx->fallback_ui->Release();
                    ui->AddRef();
                    ctx->fallback_ui = ui;
                    ctx->fallback_local_w = (float)w;
                    ctx->fallback_local_h = (float)h;
                }
            }
        }
    }

    /* Clear opaque neutral backgrounds on large panel/border/control/shape elements */
    BOOL size_match = (w >= 220.0 && h >= 150.0)
        || (h >= 240.0 && w >= 36.0)
        || (g_target_kind == GLASS_UWP_TARGET_SEARCH && w >= 300.0 && h >= 32.0);
    if (ctx->can_clear && size_match) {
        IBrush *target_brush = (g_target_kind == GLASS_UWP_TARGET_START
                                && node_in_nav
                                && w >= 120.0
                                && w <= 290.0
                                && h >= 200.0
                                && g_nav_veil_brush)
            ? g_nav_veil_brush
            : g_transparent_brush;
        IUnknown *node_unk = NULL;
        if (SUCCEEDED(node->QueryInterface(__uuidof(IUnknown), (void **)&node_unk)) && node_unk) {
            try_clear_slot(node_unk, SLOT_PANEL, target_brush, w, h, ctx->is_dark, &ctx->cleared);
            try_clear_slot(node_unk, SLOT_BORDER, target_brush, w, h, ctx->is_dark, &ctx->cleared);
            try_clear_slot(node_unk, SLOT_CONTROL, target_brush, w, h, ctx->is_dark, &ctx->cleared);
            try_clear_slot(node_unk, SLOT_SHAPE, target_brush, w, h, ctx->is_dark, &ctx->cleared);
            node_unk->Release();
        }
    }

    // Search already uses a transparent WebView. Leave its default color
    // and document intact. Forcing a second transparent background here can
    // make Windows 10 flatten the entire page against black.
    if (fe) fe->Release();
    if (ui) ui->Release();

    INT32 child_count = 0;
    if (SUCCEEDED(ctx->vth->GetChildrenCount(node, &child_count)) && child_count > 0) {
        for (INT32 i = 0; i < child_count && ctx->nodes < MAX_WALK_NODES; i++) {
            IDependencyObject *child = NULL;
            if (SUCCEEDED(ctx->vth->GetChild(node, i, &child)) && child) {
                walk_visual_tree(child, depth + 1, node_in_nav, ctx);
                child->Release();
            }
        }
    }
}

static void clamp_rect_to(RECT *rc, const RECT *bounds) {
    if (rc->left < bounds->left) rc->left = bounds->left;
    if (rc->top < bounds->top) rc->top = bounds->top;
    if (rc->right > bounds->right) rc->right = bounds->right;
    if (rc->bottom > bounds->bottom) rc->bottom = bounds->bottom;
}

static void sync_xaml_on_ui_thread(HWND core, BOOL force) {
    if (g_ui_in_sync) return;
    DWORD now = GetTickCount();
    if (!force && (now - g_last_ui_sync_tick) < 40u) return;
    g_last_ui_sync_tick = now;
    g_ui_in_sync = TRUE;
    InterlockedIncrement(&g_last_ui_syncs);

    BOOL active = (InterlockedCompareExchange(&g_cfg_active, 0, 0) != 0);
    LONG is_dark = InterlockedCompareExchange(&g_cfg_is_dark, 0, 0);

    __try {
        BOOL is_vis = core && IsWindowVisible(core) && !is_window_cloaked(core);
        BOOL ready = active && is_vis && has_live_backdrop(core);
        // A successful accent call does not prove that DWM is presenting a
        // backdrop. Until Explorer shows one, leave all Search visuals intact.
        InterlockedExchange(&g_last_ready, ready ? 1 : 0);
        if (!ready) {
            if (g_ui_was_active || g_saved_brush_count > 0) {
                restore_all_saved_ui();
            }
            if (g_clipped_visual) {
                clear_composition_clip();
            }
            if (g_target_kind == GLASS_UWP_TARGET_SEARCH && g_has_orig_xst && ensure_runtime_apis()) {
                HSTRING_HEADER wh;
                HSTRING wc = NULL;
                if (make_hstr_ref(L"Windows.UI.Xaml.Window", &wh, &wc)) {
                    IWindowStatics *ws = NULL;
                    if (SUCCEEDED(g_fn_ro_get_factory(wc, __uuidof(IWindowStatics), (void **)&ws)) && ws) {
                        IWindow *cw = NULL;
                        if (SUCCEEDED(ws->get_Current(&cw)) && cw) {
                            IXamlSourceTransparency *xst = NULL;
                            if (SUCCEEDED(cw->QueryInterface(__uuidof(IXamlSourceTransparency), (void **)&xst)) && xst) {
                                xst->put_IsBackgroundTransparent(g_orig_xst_transparent);
                                g_has_orig_xst = FALSE;
                                InterlockedExchange(&g_last_xst_now, g_orig_xst_transparent ? 1 : 0);
                                xst->Release();
                            }
                            cw->Release();
                        }
                        ws->Release();
                    }
                }
            }
            g_last_wca_state = -1;
            g_ui_was_active = FALSE;
        }
        if (!active || !is_vis) {
            publish_surface_report(core, FALSE, NULL, 0u, 0u);
            g_ui_in_sync = FALSE;
            return;
        }

        if (!ready && g_target_kind == GLASS_UWP_TARGET_SEARCH) {
            // Search has its own flyout-sized HWND. There is no need to walk
            // or modify hidden XAML while Start owns the visible menu.
            RECT rc;
            BOOL valid = GetWindowRect(core, &rc)
                && rc.right - rc.left >= 120 && rc.bottom - rc.top >= 120;
            publish_surface_report(core, valid, valid ? &rc : NULL, 0u, 0u);
            g_ui_in_sync = FALSE;
            return;
        }

        // First pass only measures StartSizingFrame. The shell posts a sync
        // after committing and showing its visual, then we can clear the XAML.
        if (ready) {
            g_ui_was_active = TRUE;
            if (g_target_kind == GLASS_UWP_TARGET_START
                && (g_last_wca_hwnd != core || g_last_wca_state != (LONG)ACCENT_DISABLED)) {
                apply_wca_policy(core, ACCENT_DISABLED, 0, 0);
                g_last_wca_state = (LONG)ACCENT_DISABLED;
                g_last_wca_hwnd = core;
            }
        }
        if (!ensure_runtime_apis() || (ready && !ensure_ui_brushes(is_dark))) {
            g_ui_in_sync = FALSE;
            return;
        }

        HSTRING_HEADER win_hdr, vth_hdr;
        HSTRING win_cls = NULL, vth_cls = NULL;
        if (!make_hstr_ref(L"Windows.UI.Xaml.Window", &win_hdr, &win_cls)
            || !make_hstr_ref(L"Windows.UI.Xaml.Media.VisualTreeHelper", &vth_hdr, &vth_cls)) {
            g_ui_in_sync = FALSE;
            return;
        }

        IWindowStatics *win_stat = NULL;
        HRESULT hr = g_fn_ro_get_factory(win_cls, __uuidof(IWindowStatics), (void **)&win_stat);
        InterlockedExchange(&g_last_win_hr, (LONG)hr);
        if (FAILED(hr) || !win_stat) {
            g_ui_in_sync = FALSE;
            return;
        }

        IWindow *cur_win = NULL;
        hr = win_stat->get_Current(&cur_win);
        win_stat->Release();
        if (FAILED(hr) || !cur_win) {
            InterlockedExchange(&g_last_win_hr, (LONG)(hr ? hr : 0x80004005L));
            g_ui_in_sync = FALSE;
            return;
        }

        if (ready && g_target_kind == GLASS_UWP_TARGET_SEARCH) {
            IXamlSourceTransparency *xst = NULL;
            HRESULT xst_hr = cur_win->QueryInterface(__uuidof(IXamlSourceTransparency), (void **)&xst);
            InterlockedExchange(&g_last_xst_hr, (LONG)xst_hr);
            if (SUCCEEDED(xst_hr) && xst) {
                boolean was = FALSE;
                if (SUCCEEDED(xst->get_IsBackgroundTransparent(&was))) {
                    if (!g_has_orig_xst) {
                        g_orig_xst_transparent = was;
                        g_has_orig_xst = TRUE;
                    }
                    InterlockedExchange(&g_last_xst_was, was ? 1 : 0);
                }
                if (!was) {
                    HRESULT phr = xst->put_IsBackgroundTransparent(TRUE);
                    InterlockedExchange(&g_last_xst_hr, (LONG)phr);
                }
                boolean now_t = FALSE;
                if (SUCCEEDED(xst->get_IsBackgroundTransparent(&now_t))) {
                    InterlockedExchange(&g_last_xst_now, now_t ? 1 : 0);
                }
                xst->Release();
            }
        }

        IUIElement *root_ui = NULL;
        hr = cur_win->get_Content(&root_ui);
        cur_win->Release();
        if (FAILED(hr) || !root_ui) {
            g_ui_in_sync = FALSE;
            return;
        }

        IVisualTreeHelperStatics *vth = NULL;
        hr = g_fn_ro_get_factory(vth_cls, __uuidof(IVisualTreeHelperStatics), (void **)&vth);
        if (FAILED(hr) || !vth) {
            root_ui->Release();
            g_ui_in_sync = FALSE;
            return;
        }

        RECT core_rc = {0, 0, 0, 0};
        GetWindowRect(core, &core_rc);
        UINT dpi = g_fn_get_dpi ? g_fn_get_dpi(core) : 96u;
        if (dpi == 0) dpi = 96u;
        double scale = (double)dpi / 96.0;

        WalkCtx ctx;
        ZeroMemory(&ctx, sizeof(ctx));
        ctx.vth = vth;
        ctx.root_ui = root_ui;
        ctx.core_dip_w = (double)(core_rc.right - core_rc.left) / scale;
        ctx.core_dip_h = (double)(core_rc.bottom - core_rc.top) / scale;
        ctx.is_dark = is_dark;
        ctx.can_clear = ready;

        IDependencyObject *walk_root = NULL;
        IUIElement *top_ui = NULL;
        LONG up_steps = 0;
        if (SUCCEEDED(root_ui->QueryInterface(__uuidof(IDependencyObject), (void **)&walk_root)) && walk_root) {
            if (g_target_kind == GLASS_UWP_TARGET_SEARCH) {
                for (int step = 0; step < 16; step++) {
                    IDependencyObject *parent = NULL;
                    if (FAILED(vth->GetParent(walk_root, &parent)) || !parent) {
                        break;
                    }
                    walk_root->Release();
                    walk_root = parent;
                    up_steps++;
                }
                InterlockedExchange(&g_last_up_steps, up_steps);
                walk_root->QueryInterface(__uuidof(IUIElement), (void **)&top_ui);
            }

            walk_visual_tree(walk_root, 0, FALSE, &ctx);
            walk_root->Release();
        }

        RECT panel_rc = core_rc;
        LONG used_frame = 0;
        if (g_target_kind == GLASS_UWP_TARGET_START) {
            if (ctx.found_start_frame) {
                Rect r = ctx.start_frame_dip;
                panel_rc.left = core_rc.left + (LONG)(r.X * scale + 0.5);
                panel_rc.top = core_rc.top + (LONG)(r.Y * scale + 0.5);
                panel_rc.right = core_rc.left + (LONG)((r.X + r.Width) * scale + 0.5);
                panel_rc.bottom = core_rc.top + (LONG)((r.Y + r.Height) * scale + 0.5);
                clamp_rect_to(&panel_rc, &core_rc);
                used_frame = 1;
            } else if (ctx.found_best_fallback) {
                Rect r = ctx.best_fallback_dip;
                panel_rc.left = core_rc.left + (LONG)(r.X * scale + 0.5);
                panel_rc.top = core_rc.top + (LONG)(r.Y * scale + 0.5);
                panel_rc.right = core_rc.left + (LONG)((r.X + r.Width) * scale + 0.5);
                panel_rc.bottom = core_rc.top + (LONG)((r.Y + r.Height) * scale + 0.5);
                clamp_rect_to(&panel_rc, &core_rc);
                used_frame = 2;
            }
        }

        BOOL valid_panel = (panel_rc.right - panel_rc.left) >= 120 && (panel_rc.bottom - panel_rc.top) >= 120;
        // A missing frame during animation is not a full-screen Start menu.
        if (g_target_kind == GLASS_UWP_TARGET_START && !used_frame) valid_panel = FALSE;

        uint32_t clip_flags = 0;
        uint32_t clipped_r_tenths = 0;
        float req_radius = (float)InterlockedCompareExchange(&g_cfg_corner_radius_tenths, 0, 0) / 10.0f;
        if (ready && valid_panel && req_radius > 0.5f) {
            BOOL clipped = FALSE;
            if (g_target_kind == GLASS_UWP_TARGET_START) {
                IUIElement *clip_ui = ctx.start_frame_ui ? ctx.start_frame_ui : ctx.fallback_ui;
                float cw = ctx.start_frame_ui ? ctx.start_frame_local_w : ctx.fallback_local_w;
                float ch = ctx.start_frame_ui ? ctx.start_frame_local_h : ctx.fallback_local_h;
                if (clip_ui) {
                    clipped = apply_composition_rounded_clip(
                        clip_ui, cw, ch, req_radius, &clipped_r_tenths);
                }
            } else {
                float sw = (float)ctx.core_dip_w;
                float sh = (float)ctx.core_dip_h;
                if (top_ui) {
                    double tw = 0.0, th = 0.0;
                    IFrameworkElement *tfe = NULL;
                    if (SUCCEEDED(top_ui->QueryInterface(__uuidof(IFrameworkElement), (void **)&tfe)) && tfe) {
                        tfe->get_ActualWidth(&tw);
                        tfe->get_ActualHeight(&th);
                        tfe->Release();
                    }
                    float cw = (tw > 10.0) ? (float)tw : sw;
                    float ch = (th > 10.0) ? (float)th : sh;
                    clipped = apply_composition_rounded_clip(
                        top_ui, cw, ch, req_radius, &clipped_r_tenths);
                }
                if (!clipped && top_ui != root_ui) {
                    clipped = apply_composition_rounded_clip(
                        root_ui, sw, sh, req_radius, &clipped_r_tenths);
                }
            }
            if (clipped) {
                clip_flags = GLASS_UWP_CLIP_APPLIED;
            } else {
                clip_flags = GLASS_UWP_CLIP_FAILED;
                clipped_r_tenths = 0;
            }
        } else if (g_clipped_visual) {
            clear_composition_clip();
        }

        if (ctx.start_frame_ui) ctx.start_frame_ui->Release();
        if (ctx.fallback_ui) ctx.fallback_ui->Release();
        if (top_ui) top_ui->Release();
        vth->Release();
        root_ui->Release();

        InterlockedExchange(&g_last_clip_flags, (LONG)clip_flags);
        InterlockedExchange(&g_last_clip_r_tenths, (LONG)clipped_r_tenths);
        InterlockedExchange(&g_last_xaml_nodes, ctx.nodes);
        InterlockedExchange(&g_last_cleared_brushes, ctx.cleared);
        InterlockedExchange(&g_last_used_frame, used_frame);
        InterlockedExchange(&g_last_panel_l, panel_rc.left);
        InterlockedExchange(&g_last_panel_t, panel_rc.top);
        InterlockedExchange(&g_last_panel_r, panel_rc.right);
        InterlockedExchange(&g_last_panel_b, panel_rc.bottom);

        publish_surface_report(core, valid_panel, &panel_rc, clip_flags, clipped_r_tenths);
    } __except (EXCEPTION_EXECUTE_HANDLER) {
    }
    g_ui_in_sync = FALSE;
}

static LRESULT CALLBACK uwp_getmsg_hook_proc(int code, WPARAM wparam, LPARAM lparam) {
    if (code >= 0 && lparam != 0 && wparam == PM_REMOVE) {
        MSG *msg = (MSG *)lparam;
        if (msg->hwnd && msg->message != 0) {
            BOOL is_sync = (g_sync_msg != 0 && msg->message == g_sync_msg);
            BOOL is_layout = (msg->message == WM_SHOWWINDOW
                              || msg->message == WM_ACTIVATE
                              || msg->message == WM_WINDOWPOSCHANGED
                              || msg->message == WM_SIZE
                              || msg->message == WM_MOUSEMOVE
                              || msg->message == 0x0249 /* WM_POINTERENTER */);
            if (is_sync || is_layout) {
                wchar_t cls[64];
                if (GetClassNameW(msg->hwnd, cls, 64) > 0 && wcscase_eq(cls, L"Windows.UI.Core.CoreWindow")) {
                    BOOL force = is_sync || (InterlockedExchange(&g_force_xaml_sync, 0) != 0);
                    sync_xaml_on_ui_thread(msg->hwnd, force);
                }
            }
        }
    }
    return CallNextHookEx(g_getmsg_hook, code, wparam, lparam);
}

static void ensure_ui_thread_hook(HWND core) {
    if (!core || !IsWindow(core)) return;
    DWORD tid = GetWindowThreadProcessId(core, NULL);
    if (tid == 0 || tid == g_hooked_tid) return;
    if (g_getmsg_hook) {
        UnhookWindowsHookEx(g_getmsg_hook);
        g_getmsg_hook = NULL;
    }
    g_getmsg_hook = SetWindowsHookExW(WH_GETMESSAGE, uwp_getmsg_hook_proc, NULL, tid);
    g_hooked_tid = g_getmsg_hook ? tid : 0;
}

static DWORD WINAPI uwp_worker_thread(LPVOID unused) {
    (void)unused;
    ensure_runtime_apis();
    g_sync_msg = RegisterWindowMessageW(L"ExplorerGlassUwpXamlSyncMsg");

    BOOL prev_active = FALSE;
    BOOL prev_visible = FALSE;
    HWND prev_core = NULL;
    LONG prev_cr_tenths = -1;
    LONG prev_is_dark = -1;
    BOOL wrote_startup = FALSE;
    DWORD visible_ticks = 0;

    for (;;) {
        GlassUwpSharedConfig cfg;
        ZeroMemory(&cfg, sizeof(cfg));
        BOOL ok = read_config_seqlock(&cfg);
        BOOL active = ok ? is_target_enabled(&cfg) : prev_active;
        BOOL cfg_visual_changed = FALSE;

        InterlockedExchange(&g_cfg_active, active ? 1 : 0);
        if (ok) {
            LONG dark_val = cfg.is_dark ? 1 : 0;
            InterlockedExchange(&g_cfg_is_dark, dark_val);
            float cr = cfg.corner_radius;
            if (cr < 0.0f) cr = 0.0f;
            if (cr > 64.0f) cr = 64.0f;
            LONG cr_tenths = (LONG)(cr * 10.0f + 0.5f);
            InterlockedExchange(&g_cfg_corner_radius_tenths, cr_tenths);
            if (prev_cr_tenths != cr_tenths || prev_is_dark != dark_val) {
                cfg_visual_changed = TRUE;
                prev_cr_tenths = cr_tenths;
                prev_is_dark = dark_val;
            }
        }

        int core_count = 0;
        HWND core = find_process_core_window(&core_count);
        BOOL has_core = (core != NULL && IsWindow(core));
        BOOL cloaked = has_core ? is_window_cloaked(core) : FALSE;
        BOOL visible = has_core ? (IsWindowVisible(core) && !cloaked) : FALSE;

        if (has_core) {
            ensure_ui_thread_hook(core);
        }

        BOOL state_changed = !wrote_startup
            || (active != prev_active)
            || (visible != prev_visible)
            || (core != prev_core)
            || cfg_visual_changed;

        if (visible) {
            visible_ticks++;
        } else {
            visible_ticks = 0;
        }

        BOOL should_post = state_changed
            || (visible && (g_target_kind == GLASS_UWP_TARGET_START
                            || visible_ticks <= 3u || (visible_ticks % 4u) == 0u));
        if (has_core && g_sync_msg != 0 && should_post) {
            if (active && visible) {
                InterlockedExchange(&g_force_xaml_sync, 1);
                PostMessageW(core, g_sync_msg, 0, 0);
            } else if ((!active && prev_active) || (prev_visible && !visible)) {
                publish_surface_report(core, FALSE, NULL, 0u, 0u);
                InterlockedExchange(&g_force_xaml_sync, 1);
                PostMessageW(core, g_sync_msg, 0, 0);
            } else {
                publish_surface_report(core, FALSE, NULL, 0u, 0u);
            }
        } else if (!has_core && state_changed) {
            publish_surface_report(NULL, FALSE, NULL, 0u, 0u);
        }

        if (ok && cfg.diag_enabled != 0 && (state_changed || (visible && (visible_ticks % 6u) == 0u))) {
            write_uwp_diag(ok, active, core, core_count, visible, cloaked);
        }
        wrote_startup = TRUE;

        prev_active = active;
        prev_visible = visible;
        prev_core = core;

        DWORD timeout_ms = (active && visible) ? 120u : 4000u;
        if (g_event_handle) {
            MsgWaitForMultipleObjects(1, &g_event_handle, FALSE, timeout_ms, QS_ALLINPUT);
        } else {
            MsgWaitForMultipleObjects(0, NULL, FALSE, timeout_ms, QS_ALLINPUT);
        }
        MSG msg;
        while (PeekMessageW(&msg, NULL, 0, 0, PM_REMOVE)) {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    return 0;
}

extern "C" __declspec(dllexport) DWORD WINAPI ExplorerGlassUwpInit(LPVOID lpParam) {
    if (!lpParam) return ERROR_INVALID_PARAMETER;
    GlassUwpInitParams params;
    memcpy(&params, lpParam, sizeof(params));

    if (InterlockedCompareExchange(&g_initialized, 1, 0) != 0) {
        return ERROR_SUCCESS;
    }

    g_target_kind = (LONG)params.target_kind;
    g_shm_handle = (HANDLE)(uintptr_t)params.shm_handle;
    g_event_handle = (HANDLE)(uintptr_t)params.event_handle;

    if (g_shm_handle) {
        g_shm_rw = (GlassUwpSharedConfig *)MapViewOfFile(
            g_shm_handle, FILE_MAP_READ | FILE_MAP_WRITE, 0, 0, sizeof(GlassUwpSharedConfig));
        g_shm_writable = (g_shm_rw != NULL);
        g_shm_view = g_shm_rw;
        if (!g_shm_view) {
            g_shm_view = (const GlassUwpSharedConfig *)MapViewOfFile(
                g_shm_handle, FILE_MAP_READ, 0, 0, sizeof(GlassUwpSharedConfig));
        }
    }

    HANDLE hThread = CreateThread(NULL, 0, uwp_worker_thread, NULL, 0, NULL);
    if (hThread) CloseHandle(hThread);
    return ERROR_SUCCESS;
}

BOOL APIENTRY DllMain(HMODULE hModule, DWORD ul_reason_for_call, LPVOID lpReserved) {
    (void)lpReserved;
    if (ul_reason_for_call == DLL_PROCESS_ATTACH) {
        DisableThreadLibraryCalls(hModule);
    }
    return TRUE;
}
