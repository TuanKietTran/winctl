#define WINCTL_SHARED
#include "../include/winctl.h"

#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#ifdef _WIN32
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#endif

static volatile LONG g_event_count = 0;

static void on_event(const winctl_event_t* ev, const char* json_utf8, void* user_data) {
    (void)user_data;
    if (ev && json_utf8 && strlen(json_utf8) > 2) {
        InterlockedIncrement(&g_event_count);
    }
}

int main(void) {
    uint32_t ver = winctl_abi_version();
    if (ver != WINCTL_ABI_VERSION) {
        fprintf(stderr, "ABI mismatch: got %u expected %u\n", ver, WINCTL_ABI_VERSION);
        return 1;
    }

    winctl_ctx_t* ctx = winctl_create();
    if (!ctx) {
        fprintf(stderr, "winctl_create failed\n");
        return 2;
    }

    char* resp = NULL;
    winctl_status_t st = winctl_exec_json(ctx, "{\"op\":\"ping\"}", &resp);
    if (st != WINCTL_OK || !resp || strstr(resp, "\"pong\":true") == NULL) {
        fprintf(stderr, "ping failed: status=%d err=%s resp=%s\n",
                st, winctl_last_error(ctx), resp ? resp : "(null)");
        winctl_string_free(resp);
        winctl_destroy(ctx);
        return 3;
    }
    winctl_string_free(resp);
    resp = NULL;

    st = winctl_windows(ctx, 0, &resp);
    if (st != WINCTL_OK || !resp || resp[0] != '[') {
        fprintf(stderr, "winctl_windows failed: status=%d err=%s\n", st, winctl_last_error(ctx));
        winctl_string_free(resp);
        winctl_destroy(ctx);
        return 4;
    }
    size_t win_json_len = strlen(resp);
    winctl_string_free(resp);
    resp = NULL;

    /* Test invalid ref produces WINCTL_ERR_STALE_REF and non-empty last_error */
    st = winctl_click_ref(ctx, "e99999", 0, NULL);
    if (st != WINCTL_ERR_STALE_REF) {
        fprintf(stderr, "expected WINCTL_ERR_STALE_REF, got %d\n", st);
        winctl_destroy(ctx);
        return 5;
    }
    const char* err_msg = winctl_last_error(ctx);
    if (!err_msg || strlen(err_msg) == 0) {
        fprintf(stderr, "expected non-empty last_error\n");
        winctl_destroy(ctx);
        return 6;
    }

    /* Start and stop native C event stream */
    winctl_watch_opts_t opts;
    memset(&opts, 0, sizeof(opts));
    opts.debounce_ms = 10;

    winctl_stream_t* stream = winctl_watch_start(ctx, &opts, on_event, NULL);
    if (!stream) {
        fprintf(stderr, "winctl_watch_start failed: %s\n", winctl_last_error(ctx));
        winctl_destroy(ctx);
        return 7;
    }
    Sleep(100);
    st = winctl_watch_stop(stream);
    if (st != WINCTL_OK) {
        fprintf(stderr, "winctl_watch_stop failed: %d\n", st);
        winctl_destroy(ctx);
        return 8;
    }

    /* Native hardware C ABI smoke (Wi-Fi + NICs) */
    st = winctl_wifi_status(ctx, &resp);
    if (st != WINCTL_OK || !resp || resp[0] != '[') {
        fprintf(stderr, "winctl_wifi_status failed: status=%d err=%s\n", st, winctl_last_error(ctx));
        winctl_string_free(resp);
        winctl_destroy(ctx);
        return 9;
    }
    winctl_string_free(resp);
    resp = NULL;

    st = winctl_net_list(ctx, 0, &resp);
    if (st != WINCTL_OK || !resp || resp[0] != '[') {
        fprintf(stderr, "winctl_net_list failed: status=%d err=%s\n", st, winctl_last_error(ctx));
        winctl_string_free(resp);
        winctl_destroy(ctx);
        return 10;
    }
    winctl_string_free(resp);
    resp = NULL;

    winctl_destroy(ctx);
    printf("c_abi_test ok: abi=%u windows_json_bytes=%zu events_seen=%ld\n",
           ver, win_json_len, (long)g_event_count);
    return 0;
}
