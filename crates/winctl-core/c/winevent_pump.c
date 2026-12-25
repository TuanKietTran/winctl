#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <stdint.h>
#include <stdlib.h>

typedef struct winctl_raw_event {
    uint32_t event_id;
    uint64_t hwnd;
    uint32_t pid;
    uint32_t tid;
    int32_t  id_object;
    int32_t  id_child;
    uint32_t event_time;
} winctl_raw_event_t;

typedef void (*winctl_raw_event_cb)(const winctl_raw_event_t* ev, void* user_data);

typedef struct winctl_pump {
    HANDLE              thread;
    DWORD               thread_id;
    HANDLE              ready_event;
    DWORD               target_pid;
    winctl_raw_event_cb callback;
    void*               user_data;
    int                 hook_ok;
} winctl_pump_t;

static __declspec(thread) winctl_pump_t* g_tls_pump = NULL;

static void CALLBACK winevent_proc(
    HWINEVENTHOOK hook,
    DWORD event_id,
    HWND hwnd,
    LONG id_object,
    LONG id_child,
    DWORD event_thread,
    DWORD event_time
) {
    (void)hook;
    winctl_pump_t* pump = g_tls_pump;
    if (!pump || !pump->callback) {
        return;
    }

    DWORD pid = 0;
    if (hwnd) {
        GetWindowThreadProcessId(hwnd, &pid);
    }

    winctl_raw_event_t ev;
    ev.event_id   = (uint32_t)event_id;
    ev.hwnd       = (uint64_t)(uintptr_t)hwnd;
    ev.pid        = (uint32_t)pid;
    ev.tid        = (uint32_t)event_thread;
    ev.id_object  = (int32_t)id_object;
    ev.id_child   = (int32_t)id_child;
    ev.event_time = (uint32_t)event_time;

    pump->callback(&ev, pump->user_data);
}

static DWORD WINAPI pump_thread_main(LPVOID param) {
    winctl_pump_t* pump = (winctl_pump_t*)param;
    g_tls_pump = pump;

    /* Force message queue creation before signaling ready. */
    MSG msg;
    PeekMessageW(&msg, NULL, WM_USER, WM_USER, PM_NOREMOVE);

    DWORD flags = WINEVENT_OUTOFCONTEXT;
    if (pump->target_pid == 0) {
        flags |= WINEVENT_SKIPOWNPROCESS;
    }
    /* Install targeted ranges covering foreground, move/size, minimize/restore,
       and object create/destroy/show/hide/focus/name/value changes. */
    HWINEVENTHOOK h_sys = SetWinEventHook(
        EVENT_SYSTEM_FOREGROUND,
        EVENT_SYSTEM_MINIMIZEEND,
        NULL,
        winevent_proc,
        pump->target_pid,
        0,
        flags
    );
    HWINEVENTHOOK h_obj = SetWinEventHook(
        EVENT_OBJECT_CREATE,
        EVENT_OBJECT_VALUECHANGE,
        NULL,
        winevent_proc,
        pump->target_pid,
        0,
        flags
    );

    pump->hook_ok = (h_sys != NULL || h_obj != NULL) ? 1 : 0;
    SetEvent(pump->ready_event);

    if (pump->hook_ok) {
        while (GetMessageW(&msg, NULL, 0, 0) > 0) {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    if (h_sys) {
        UnhookWinEvent(h_sys);
    }
    if (h_obj) {
        UnhookWinEvent(h_obj);
    }
    g_tls_pump = NULL;
    return 0;
}

winctl_pump_t* winctl_pump_start(
    uint32_t target_pid,
    winctl_raw_event_cb callback,
    void* user_data
) {
    if (!callback) {
        return NULL;
    }

    winctl_pump_t* pump = (winctl_pump_t*)calloc(1, sizeof(winctl_pump_t));
    if (!pump) {
        return NULL;
    }

    pump->target_pid = (DWORD)target_pid;
    pump->callback   = callback;
    pump->user_data  = user_data;
    pump->ready_event = CreateEventW(NULL, TRUE, FALSE, NULL);
    if (!pump->ready_event) {
        free(pump);
        return NULL;
    }

    pump->thread = CreateThread(NULL, 0, pump_thread_main, pump, 0, &pump->thread_id);
    if (!pump->thread) {
        CloseHandle(pump->ready_event);
        free(pump);
        return NULL;
    }

    WaitForSingleObject(pump->ready_event, 3000);
    CloseHandle(pump->ready_event);
    pump->ready_event = NULL;

    if (!pump->hook_ok) {
        PostThreadMessageW(pump->thread_id, WM_QUIT, 0, 0);
        WaitForSingleObject(pump->thread, 2000);
        CloseHandle(pump->thread);
        free(pump);
        return NULL;
    }

    return pump;
}

void winctl_pump_stop(winctl_pump_t* pump) {
    if (!pump) {
        return;
    }
    if (pump->thread) {
        PostThreadMessageW(pump->thread_id, WM_QUIT, 0, 0);
        WaitForSingleObject(pump->thread, 3000);
        CloseHandle(pump->thread);
        pump->thread = NULL;
    }
    free(pump);
}
