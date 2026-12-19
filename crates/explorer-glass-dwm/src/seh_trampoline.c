#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <stdint.h>

/* ERROR_NOACCESS mapped to HRESULT: 0x800703E6 */
static const HRESULT E_SEH_FAULT = (HRESULT)0x800703E6L;

typedef HRESULT (WINAPI *PFN_DwmpCreateSharedVirtualDesktopVisual)(
    HWND hwndDestination,
    void* pDCompDevice,
    void** ppVisual,
    intptr_t* phThumbnailId
);

typedef HRESULT (WINAPI *PFN_DwmpUpdateSharedVirtualDesktopVisual7)(
    intptr_t hThumbnailId,
    const HWND* phwndsInclude,
    DWORD chwndsInclude,
    const HWND* phwndsExclude,
    DWORD chwndsExclude,
    RECT* prcSource,
    SIZE* pDestinationSize
);

typedef HRESULT (WINAPI *PFN_DwmpUpdateSharedVirtualDesktopVisual8)(
    intptr_t hThumbnailId,
    const HWND* phwndsInclude,
    DWORD chwndsInclude,
    const HWND* phwndsExclude,
    DWORD chwndsExclude,
    RECT* prcSource,
    SIZE* pDestinationSize,
    DWORD dwFlags
);

typedef HRESULT (WINAPI *PFN_DwmpCreateSharedThumbnailVisual)(
    HWND hwndDestination,
    HWND hwndSource,
    DWORD dwThumbnailFlags,
    const void* pThumbnailProperties,
    void* pDCompDevice,
    void** ppVisual,
    intptr_t* phThumbnailId
);

HRESULT seh_call_create_shared_visual(
    void* fn_ptr,
    HWND hwnd_dest,
    void* dcomp_device,
    void** out_visual,
    intptr_t* out_thumb
) {
    if (!fn_ptr || !out_visual || !out_thumb) {
        return E_POINTER;
    }
    __try {
        PFN_DwmpCreateSharedVirtualDesktopVisual fn =
            (PFN_DwmpCreateSharedVirtualDesktopVisual)fn_ptr;
        return fn(hwnd_dest, dcomp_device, out_visual, out_thumb);
    } __except (EXCEPTION_EXECUTE_HANDLER) {
        *out_visual = NULL;
        *out_thumb = 0;
        return E_SEH_FAULT;
    }
}

HRESULT seh_call_update_shared_visual_7(
    void* fn_ptr,
    intptr_t thumb,
    const HWND* include_hwnds,
    DWORD include_count,
    const HWND* exclude_hwnds,
    DWORD exclude_count,
    RECT* src_rect,
    SIZE* dest_size
) {
    if (!fn_ptr || !src_rect || !dest_size) {
        return E_POINTER;
    }
    __try {
        PFN_DwmpUpdateSharedVirtualDesktopVisual7 fn =
            (PFN_DwmpUpdateSharedVirtualDesktopVisual7)fn_ptr;
        return fn(
            thumb,
            include_hwnds,
            include_count,
            exclude_hwnds,
            exclude_count,
            src_rect,
            dest_size
        );
    } __except (EXCEPTION_EXECUTE_HANDLER) {
        return E_SEH_FAULT;
    }
}

HRESULT seh_call_update_shared_visual(
    void* fn_ptr,
    intptr_t thumb,
    const HWND* include_hwnds,
    DWORD include_count,
    const HWND* exclude_hwnds,
    DWORD exclude_count,
    RECT* src_rect,
    SIZE* dest_size,
    DWORD flags
) {
    if (!fn_ptr || !src_rect || !dest_size) {
        return E_POINTER;
    }
    __try {
        PFN_DwmpUpdateSharedVirtualDesktopVisual8 fn =
            (PFN_DwmpUpdateSharedVirtualDesktopVisual8)fn_ptr;
        return fn(
            thumb,
            include_hwnds,
            include_count,
            exclude_hwnds,
            exclude_count,
            src_rect,
            dest_size,
            flags
        );
    } __except (EXCEPTION_EXECUTE_HANDLER) {
        return E_SEH_FAULT;
    }
}

HRESULT seh_call_create_single_thumbnail_visual(
    void* fn_ptr,
    HWND hwnd_dest,
    HWND hwnd_src,
    DWORD thumb_flags,
    const void* thumb_props,
    void* dcomp_device,
    void** out_visual,
    intptr_t* out_thumb
) {
    if (!fn_ptr || !out_visual || !out_thumb) {
        return E_POINTER;
    }
    __try {
        PFN_DwmpCreateSharedThumbnailVisual fn =
            (PFN_DwmpCreateSharedThumbnailVisual)fn_ptr;
        return fn(
            hwnd_dest,
            hwnd_src,
            thumb_flags,
            thumb_props,
            dcomp_device,
            out_visual,
            out_thumb
        );
    } __except (EXCEPTION_EXECUTE_HANDLER) {
        *out_visual = NULL;
        *out_thumb = 0;
        return E_SEH_FAULT;
    }
}
