#ifndef WINCTL_H
#define WINCTL_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

#if defined(_WIN32) && defined(WINCTL_SHARED)
#  ifdef WINCTL_EXPORTS
#    define WINCTL_API __declspec(dllexport)
#  else
#    define WINCTL_API __declspec(dllimport)
#  endif
#else
#  define WINCTL_API
#endif

#define WINCTL_ABI_VERSION 1u

typedef enum winctl_status {
    WINCTL_OK                 = 0,
    WINCTL_ERR_NOT_FOUND      = 1,
    WINCTL_ERR_STALE_REF      = 2,
    WINCTL_ERR_FOCUS_LOST     = 3,
    WINCTL_ERR_MODIFIERS_HELD = 4,
    WINCTL_ERR_ELEVATION      = 5,
    WINCTL_ERR_MINIMIZED      = 6,
    WINCTL_ERR_BLANK_CAPTURE  = 7,
    WINCTL_ERR_TIMEOUT        = 8,
    WINCTL_ERR_UNSUPPORTED    = 9,
    WINCTL_ERR_INVALID_INPUT  = 10,
    WINCTL_ERR_IPC            = 11,
    WINCTL_ERR_WIN32          = 12,
    WINCTL_ERR_UIA            = 13,
    WINCTL_ERR_CDP            = 14,
    WINCTL_ERR_IO             = 15,
    WINCTL_ERR_INTERNAL       = 16,
    WINCTL_ERR_POLICY_DENIED  = 17
} winctl_status_t;

typedef enum winctl_event_kind {
    WINCTL_EVENT_FOREGROUND = 1,
    WINCTL_EVENT_FOCUS      = 2,
    WINCTL_EVENT_CREATE     = 3,
    WINCTL_EVENT_DESTROY    = 4,
    WINCTL_EVENT_SHOW       = 5,
    WINCTL_EVENT_HIDE       = 6,
    WINCTL_EVENT_TITLE      = 7,
    WINCTL_EVENT_VALUE      = 8,
    WINCTL_EVENT_MOVE_SIZE  = 9,
    WINCTL_EVENT_MINIMIZE   = 10,
    WINCTL_EVENT_RESTORE    = 11,
    WINCTL_EVENT_FRAME      = 12,
    WINCTL_EVENT_CDP        = 13
} winctl_event_kind_t;

typedef struct winctl_rect {
    int32_t x;
    int32_t y;
    int32_t w;
    int32_t h;
} winctl_rect_t;

typedef struct winctl_event {
    uint64_t            seq;
    uint64_t            ts_ms;
    winctl_event_kind_t kind;
    uint64_t            hwnd;
    uint32_t            pid;
    uint32_t            tid;
    int32_t             id_object;
    int32_t             id_child;
    winctl_rect_t       rect;
} winctl_event_t;

typedef struct winctl_watch_opts {
    uint64_t    hwnd;          /* 0 = all windows */
    uint32_t    pid;           /* 0 = all processes */
    uint32_t    event_mask;    /* 0 = all events; bit (1u << kind) */
    uint32_t    debounce_ms;   /* 0 = no debounce */
    uint32_t    frame_ms;      /* 0 = disabled; >0 = visual delta stream interval */
    const char* cdp_url;       /* NULL = disabled */
} winctl_watch_opts_t;

typedef struct winctl_ctx winctl_ctx_t;
typedef struct winctl_stream winctl_stream_t;

typedef void (*winctl_event_cb)(
    const winctl_event_t* event,
    const char* json_utf8,
    void* user_data
);

/* ABI metadata */
WINCTL_API uint32_t winctl_abi_version(void);

/* Context lifecycle */
WINCTL_API winctl_ctx_t* winctl_create(void);
WINCTL_API void          winctl_destroy(winctl_ctx_t* ctx);

/* Last error message (UTF-8, owned by ctx; valid until next call on ctx) */
WINCTL_API const char*   winctl_last_error(const winctl_ctx_t* ctx);

/* Free any heap string returned by winctl_* calls */
WINCTL_API void          winctl_string_free(char* ptr);

/* Generic JSON request/response execution */
WINCTL_API winctl_status_t winctl_exec_json(
    winctl_ctx_t* ctx,
    const char* request_json_utf8,
    char** out_response_json_utf8
);

/* Fast-path typed operations (out_json_utf8 may be NULL if caller ignores payload) */
WINCTL_API winctl_status_t winctl_windows(
    winctl_ctx_t* ctx,
    int include_all,
    char** out_json_utf8
);

WINCTL_API winctl_status_t winctl_snapshot(
    winctl_ctx_t* ctx,
    uint64_t hwnd,
    int interactive_only,
    uint32_t max_depth,
    uint32_t max_nodes,
    int diff,
    char** out_json_utf8
);

WINCTL_API winctl_status_t winctl_click_ref(
    winctl_ctx_t* ctx,
    const char* ref_id,
    int foreground,
    char** out_json_utf8
);

WINCTL_API winctl_status_t winctl_type_ref(
    winctl_ctx_t* ctx,
    const char* ref_id,
    const char* text_utf8,
    int clear_first,
    int press_enter,
    int foreground,
    char** out_json_utf8
);

WINCTL_API winctl_status_t winctl_shot(
    winctl_ctx_t* ctx,
    uint64_t hwnd,
    const char* out_path_utf8,
    uint32_t max_dim,
    int with_som,
    char** out_json_utf8
);

/* Event-based push streaming */
WINCTL_API winctl_stream_t* winctl_watch_start(
    winctl_ctx_t* ctx,
    const winctl_watch_opts_t* opts,
    winctl_event_cb callback,
    void* user_data
);

WINCTL_API winctl_status_t winctl_watch_stop(winctl_stream_t* stream);

/* Native hardware / firmware fast paths */
WINCTL_API winctl_status_t winctl_audio_volume(
    winctl_ctx_t* ctx,
    uint32_t level_pct,
    const char* device_filter_utf8,
    char** out_json_utf8
);

WINCTL_API winctl_status_t winctl_display_brightness(
    winctl_ctx_t* ctx,
    uint32_t display_index,
    uint32_t level_pct,
    const char* method_utf8,
    char** out_json_utf8
);

WINCTL_API winctl_status_t winctl_wifi_status(
    winctl_ctx_t* ctx,
    char** out_json_utf8
);

WINCTL_API winctl_status_t winctl_net_list(
    winctl_ctx_t* ctx,
    int include_loopback,
    char** out_json_utf8
);

/* Controller passkey elevation gate (RFC 6238 TOTP) */
WINCTL_API winctl_status_t winctl_auth_unlock(
    winctl_ctx_t* ctx,
    const char* totp_code_utf8,
    uint64_t ttl_secs,
    char** out_json_utf8
);

WINCTL_API winctl_status_t winctl_auth_lock(winctl_ctx_t* ctx);

/* Native anywhere overlays (zero browser/WebView) */
WINCTL_API winctl_status_t winctl_prompt_open(
    winctl_ctx_t* ctx,
    const char* header_utf8,
    const char* initial_utf8,
    int at_cursor,
    uint32_t timeout_ms,
    char** out_json_utf8
);

WINCTL_API winctl_status_t winctl_sketch_open(
    winctl_ctx_t* ctx,
    const char* out_path_utf8,
    int full_screen,
    uint32_t timeout_ms,
    char** out_json_utf8
);

WINCTL_API winctl_status_t winctl_snip_open(
    winctl_ctx_t* ctx,
    const char* out_path_utf8,
    uint32_t timeout_ms,
    char** out_json_utf8
);

WINCTL_API winctl_status_t winctl_pick_open(
    winctl_ctx_t* ctx,
    int copy_hex,
    uint32_t timeout_ms,
    char** out_json_utf8
);

WINCTL_API winctl_status_t winctl_hud_show(
    winctl_ctx_t* ctx,
    const char* title_utf8,
    const char* text_utf8,
    uint32_t ttl_ms,
    int32_t x,
    int32_t y
);

/* Animated transparent background indicator (style: 0=mambo, 1=crab, 2=orb, 3=code) */
WINCTL_API winctl_status_t winctl_indicator_show(
    const char* style_utf8,
    const char* label_utf8,
    int32_t x,
    int32_t y,
    uint32_t duration_ms
);

#ifdef __cplusplus
}
#endif

#endif /* WINCTL_H */
