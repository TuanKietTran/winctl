use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::ptr;
use std::sync::Mutex;

use winctl_core::engine::{ABI_VERSION, Engine};
use winctl_core::error::ErrorCode;
use winctl_core::events::EventStreamHandle;
use winctl_core::protocol::{InputMode, MouseButton, Request, WatchOptions, WindowTarget};

#[repr(C)]
pub struct WinctlRect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

#[repr(C)]
pub struct WinctlEvent {
    pub seq: u64,
    pub ts_ms: u64,
    pub kind: u32,
    pub hwnd: u64,
    pub pid: u32,
    pub tid: u32,
    pub id_object: i32,
    pub id_child: i32,
    pub rect: WinctlRect,
}

#[repr(C)]
pub struct WinctlWatchOpts {
    pub hwnd: u64,
    pub pid: u32,
    pub event_mask: u32,
    pub debounce_ms: u32,
    pub frame_ms: u32,
    pub cdp_url: *const c_char,
}

pub type WinctlEventCb =
    extern "C" fn(event: *const WinctlEvent, json_utf8: *const c_char, user_data: *mut c_void);

pub struct WinctlCtx {
    engine: Engine,
    last_error: Mutex<CString>,
}

pub struct WinctlStream {
    handle: Option<EventStreamHandle>,
}

impl WinctlCtx {
    fn set_error(&self, msg: &str) {
        let safe = msg.replace('\0', " ");
        if let Ok(mut guard) = self.last_error.lock() {
            *guard = CString::new(safe).unwrap_or_default();
        }
    }

    fn clear_error(&self) {
        if let Ok(mut guard) = self.last_error.lock() {
            *guard = CString::default();
        }
    }
}

fn write_out_string(out: *mut *mut c_char, s: String) -> i32 {
    if out.is_null() {
        return 0;
    }
    let safe = s.replace('\0', " ");
    match CString::new(safe) {
        Ok(cs) => {
            unsafe {
                *out = cs.into_raw();
            }
            0
        }
        Err(_) => ErrorCode::Internal.as_abi_status(),
    }
}

fn cstr_opt(ptr: *const c_char) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    unsafe { CStr::from_ptr(ptr).to_str().ok().map(String::from) }
}

fn exec_and_return(ctx: &WinctlCtx, req: Request, out_json: *mut *mut c_char) -> c_int {
    let resp = ctx.engine.execute(req);
    if resp.ok {
        ctx.clear_error();
        let payload = resp.data.unwrap_or(serde_json::Value::Null).to_string();
        write_out_string(out_json, payload)
    } else {
        let err = resp.error.unwrap_or(winctl_core::protocol::ErrorPayload {
            code: ErrorCode::Internal,
            message: "unknown error".to_string(),
        });
        ctx.set_error(&err.message);
        err.code.as_abi_status()
    }
}

#[no_mangle]
pub extern "C" fn winctl_abi_version() -> u32 {
    ABI_VERSION
}

#[no_mangle]
pub extern "C" fn winctl_create() -> *mut WinctlCtx {
    match Engine::new("ffi") {
        Ok(engine) => Box::into_raw(Box::new(WinctlCtx {
            engine,
            last_error: Mutex::new(CString::default()),
        })),
        Err(_) => ptr::null_mut(),
    }
}

#[no_mangle]
pub extern "C" fn winctl_destroy(ctx: *mut WinctlCtx) {
    if !ctx.is_null() {
        unsafe {
            drop(Box::from_raw(ctx));
        }
    }
}

#[no_mangle]
pub extern "C" fn winctl_last_error(ctx: *const WinctlCtx) -> *const c_char {
    if ctx.is_null() {
        return ptr::null();
    }
    let ctx = unsafe { &*ctx };
    // Return pointer to current error string (valid until next call on ctx)
    match ctx.last_error.lock() {
        Ok(guard) => guard.as_ptr(),
        Err(_) => ptr::null(),
    }
}

#[no_mangle]
pub extern "C" fn winctl_string_free(ptr: *mut c_char) {
    if !ptr.is_null() {
        unsafe {
            drop(CString::from_raw(ptr));
        }
    }
}

#[no_mangle]
pub extern "C" fn winctl_exec_json(
    ctx: *mut WinctlCtx,
    request_json_utf8: *const c_char,
    out_response_json_utf8: *mut *mut c_char,
) -> c_int {
    if ctx.is_null() || request_json_utf8.is_null() {
        return ErrorCode::InvalidInput.as_abi_status();
    }
    let ctx = unsafe { &*ctx };
    let Some(req_str) = cstr_opt(request_json_utf8) else {
        ctx.set_error("invalid UTF-8 request JSON");
        return ErrorCode::InvalidInput.as_abi_status();
    };
    let req: Request = match serde_json::from_str(&req_str) {
        Ok(r) => r,
        Err(e) => {
            ctx.set_error(&format!("JSON parse error: {e}"));
            return ErrorCode::InvalidInput.as_abi_status();
        }
    };
    let resp = ctx.engine.execute(req);
    let json_text = serde_json::to_string(&resp).unwrap_or_else(|_| "{}".to_string());
    let _ = write_out_string(out_response_json_utf8, json_text);
    if resp.ok {
        ctx.clear_error();
        0
    } else {
        let code = resp
            .error
            .as_ref()
            .map(|e| {
                ctx.set_error(&e.message);
                e.code.as_abi_status()
            })
            .unwrap_or_else(|| ErrorCode::Internal.as_abi_status());
        code
    }
}

#[no_mangle]
pub extern "C" fn winctl_windows(
    ctx: *mut WinctlCtx,
    include_all: c_int,
    out_json_utf8: *mut *mut c_char,
) -> c_int {
    if ctx.is_null() {
        return ErrorCode::InvalidInput.as_abi_status();
    }
    let ctx = unsafe { &*ctx };
    exec_and_return(
        ctx,
        Request::Windows {
            all: include_all != 0,
        },
        out_json_utf8,
    )
}

#[no_mangle]
pub extern "C" fn winctl_snapshot(
    ctx: *mut WinctlCtx,
    hwnd: u64,
    interactive_only: c_int,
    max_depth: u32,
    max_nodes: u32,
    diff: c_int,
    out_json_utf8: *mut *mut c_char,
) -> c_int {
    if ctx.is_null() {
        return ErrorCode::InvalidInput.as_abi_status();
    }
    let ctx = unsafe { &*ctx };
    let target = WindowTarget {
        hwnd: if hwnd != 0 { Some(hwnd) } else { None },
        ..Default::default()
    };
    exec_and_return(
        ctx,
        Request::Snapshot {
            target,
            interactive: interactive_only != 0,
            max_depth: if max_depth == 0 { 12 } else { max_depth },
            max_nodes: if max_nodes == 0 {
                300
            } else {
                max_nodes as usize
            },
            diff: diff != 0,
        },
        out_json_utf8,
    )
}

#[no_mangle]
pub extern "C" fn winctl_click_ref(
    ctx: *mut WinctlCtx,
    ref_id: *const c_char,
    foreground: c_int,
    out_json_utf8: *mut *mut c_char,
) -> c_int {
    if ctx.is_null() {
        return ErrorCode::InvalidInput.as_abi_status();
    }
    let ctx = unsafe { &*ctx };
    let Some(rid) = cstr_opt(ref_id) else {
        ctx.set_error("ref_id is null or invalid UTF-8");
        return ErrorCode::InvalidInput.as_abi_status();
    };
    exec_and_return(
        ctx,
        Request::Click {
            ref_id: Some(rid),
            x: None,
            y: None,
            target: WindowTarget::default(),
            mode: if foreground != 0 {
                InputMode::Foreground
            } else {
                InputMode::Auto
            },
            button: MouseButton::Left,
            double: false,
            focus: foreground != 0,
            force: false,
        },
        out_json_utf8,
    )
}

#[no_mangle]
pub extern "C" fn winctl_type_ref(
    ctx: *mut WinctlCtx,
    ref_id: *const c_char,
    text_utf8: *const c_char,
    clear_first: c_int,
    press_enter: c_int,
    foreground: c_int,
    out_json_utf8: *mut *mut c_char,
) -> c_int {
    if ctx.is_null() {
        return ErrorCode::InvalidInput.as_abi_status();
    }
    let ctx = unsafe { &*ctx };
    let Some(rid) = cstr_opt(ref_id) else {
        ctx.set_error("ref_id is null or invalid UTF-8");
        return ErrorCode::InvalidInput.as_abi_status();
    };
    let Some(text) = cstr_opt(text_utf8) else {
        ctx.set_error("text_utf8 is null or invalid UTF-8");
        return ErrorCode::InvalidInput.as_abi_status();
    };
    exec_and_return(
        ctx,
        Request::Type {
            ref_id: Some(rid),
            text,
            target: WindowTarget::default(),
            mode: if foreground != 0 {
                InputMode::Foreground
            } else {
                InputMode::Auto
            },
            clear: clear_first != 0,
            enter: press_enter != 0,
            focus: foreground != 0,
            force: false,
        },
        out_json_utf8,
    )
}

#[no_mangle]
pub extern "C" fn winctl_shot(
    ctx: *mut WinctlCtx,
    hwnd: u64,
    out_path_utf8: *const c_char,
    max_dim: u32,
    with_som: c_int,
    out_json_utf8: *mut *mut c_char,
) -> c_int {
    if ctx.is_null() {
        return ErrorCode::InvalidInput.as_abi_status();
    }
    let ctx = unsafe { &*ctx };
    let Some(out) = cstr_opt(out_path_utf8) else {
        ctx.set_error("out_path_utf8 is null or invalid UTF-8");
        return ErrorCode::InvalidInput.as_abi_status();
    };
    let target = WindowTarget {
        hwnd: if hwnd != 0 { Some(hwnd) } else { None },
        ..Default::default()
    };
    exec_and_return(
        ctx,
        Request::Shot {
            target,
            out,
            screen: false,
            max_dim: if max_dim == 0 { 1920 } else { max_dim },
            som: with_som != 0,
        },
        out_json_utf8,
    )
}

#[no_mangle]
pub extern "C" fn winctl_watch_start(
    ctx: *mut WinctlCtx,
    opts: *const WinctlWatchOpts,
    callback: Option<WinctlEventCb>,
    user_data: *mut c_void,
) -> *mut WinctlStream {
    if ctx.is_null() {
        return ptr::null_mut();
    }
    let ctx = unsafe { &*ctx };
    let Some(cb) = callback else {
        ctx.set_error("callback must not be null");
        return ptr::null_mut();
    };

    let watch_opts = if opts.is_null() {
        WatchOptions::default()
    } else {
        let o = unsafe { &*opts };
        WatchOptions {
            target: WindowTarget {
                hwnd: if o.hwnd != 0 { Some(o.hwnd) } else { None },
                pid: if o.pid != 0 { Some(o.pid) } else { None },
                cdp: cstr_opt(o.cdp_url),
                ..Default::default()
            },
            event_mask: o.event_mask,
            debounce_ms: o.debounce_ms as u64,
            frame_ms: o.frame_ms as u64,
            max_events: None,
            duration_ms: None,
        }
    };

    let ud = user_data as usize;
    match ctx.engine.start_watch(watch_opts, move |ev| {
        let c_ev = WinctlEvent {
            seq: ev.seq,
            ts_ms: ev.ts_ms,
            kind: ev.kind.as_abi_id(),
            hwnd: ev.hwnd,
            pid: ev.pid,
            tid: ev.tid,
            id_object: ev.id_object,
            id_child: ev.id_child,
            rect: WinctlRect {
                x: ev.rect.x,
                y: ev.rect.y,
                w: ev.rect.w,
                h: ev.rect.h,
            },
        };
        let json_str = serde_json::to_string(&ev).unwrap_or_else(|_| "{}".to_string());
        if let Ok(cs) = CString::new(json_str.replace('\0', " ")) {
            cb(&c_ev, cs.as_ptr(), ud as *mut c_void);
        }
    }) {
        Ok(handle) => {
            ctx.clear_error();
            Box::into_raw(Box::new(WinctlStream {
                handle: Some(handle),
            }))
        }
        Err(e) => {
            ctx.set_error(&e.message);
            ptr::null_mut()
        }
    }
}

#[no_mangle]
pub extern "C" fn winctl_watch_stop(stream: *mut WinctlStream) -> c_int {
    if stream.is_null() {
        return ErrorCode::InvalidInput.as_abi_status();
    }
    let mut boxed = unsafe { Box::from_raw(stream) };
    if let Some(h) = boxed.handle.take() {
        h.stop();
    }
    0
}

#[no_mangle]
pub extern "C" fn winctl_audio_volume(
    ctx: *mut WinctlCtx,
    level_pct: u32,
    device_filter_utf8: *const c_char,
    out_json_utf8: *mut *mut c_char,
) -> c_int {
    if ctx.is_null() {
        return ErrorCode::InvalidInput.as_abi_status();
    }
    let ctx = unsafe { &*ctx };
    exec_and_return(
        ctx,
        Request::AudioVolume {
            level: level_pct,
            device: cstr_opt(device_filter_utf8),
            capture: false,
        },
        out_json_utf8,
    )
}

#[no_mangle]
pub extern "C" fn winctl_display_brightness(
    ctx: *mut WinctlCtx,
    display_index: u32,
    level_pct: u32,
    method_utf8: *const c_char,
    out_json_utf8: *mut *mut c_char,
) -> c_int {
    if ctx.is_null() {
        return ErrorCode::InvalidInput.as_abi_status();
    }
    let ctx = unsafe { &*ctx };
    exec_and_return(
        ctx,
        Request::DisplayBrightness {
            index: display_index,
            level: level_pct,
            method: cstr_opt(method_utf8).unwrap_or_else(|| "auto".to_string()),
        },
        out_json_utf8,
    )
}

#[no_mangle]
pub extern "C" fn winctl_wifi_status(
    ctx: *mut WinctlCtx,
    out_json_utf8: *mut *mut c_char,
) -> c_int {
    if ctx.is_null() {
        return ErrorCode::InvalidInput.as_abi_status();
    }
    let ctx = unsafe { &*ctx };
    exec_and_return(ctx, Request::WifiStatus, out_json_utf8)
}

#[no_mangle]
pub extern "C" fn winctl_net_list(
    ctx: *mut WinctlCtx,
    include_loopback: c_int,
    out_json_utf8: *mut *mut c_char,
) -> c_int {
    if ctx.is_null() {
        return ErrorCode::InvalidInput.as_abi_status();
    }
    let ctx = unsafe { &*ctx };
    exec_and_return(
        ctx,
        Request::NetList {
            loopback: include_loopback != 0,
        },
        out_json_utf8,
    )
}

#[no_mangle]
pub extern "C" fn winctl_auth_unlock(
    ctx: *mut WinctlCtx,
    totp_code_utf8: *const c_char,
    ttl_secs: u64,
    out_json_utf8: *mut *mut c_char,
) -> c_int {
    if ctx.is_null() {
        return ErrorCode::InvalidInput.as_abi_status();
    }
    let ctx = unsafe { &*ctx };
    let Some(code) = cstr_opt(totp_code_utf8) else {
        ctx.set_error("totp_code_utf8 is null or invalid UTF-8");
        return ErrorCode::InvalidInput.as_abi_status();
    };
    exec_and_return(
        ctx,
        Request::AuthUnlock {
            code,
            ttl_secs: if ttl_secs == 0 { 300 } else { ttl_secs },
        },
        out_json_utf8,
    )
}

#[no_mangle]
pub extern "C" fn winctl_auth_lock(ctx: *mut WinctlCtx) -> c_int {
    if ctx.is_null() {
        return ErrorCode::InvalidInput.as_abi_status();
    }
    let ctx = unsafe { &*ctx };
    exec_and_return(ctx, Request::AuthLock, ptr::null_mut())
}

#[no_mangle]
pub extern "C" fn winctl_prompt_open(
    ctx: *mut WinctlCtx,
    header_utf8: *const c_char,
    initial_utf8: *const c_char,
    at_cursor: c_int,
    timeout_ms: u32,
    out_json_utf8: *mut *mut c_char,
) -> c_int {
    if ctx.is_null() {
        return ErrorCode::InvalidInput.as_abi_status();
    }
    let ctx = unsafe { &*ctx };
    exec_and_return(
        ctx,
        Request::Prompt {
            header: cstr_opt(header_utf8).unwrap_or_else(|| "winctl prompt".to_string()),
            initial: cstr_opt(initial_utf8).unwrap_or_default(),
            at_cursor: at_cursor != 0,
            timeout_ms,
            attachment: None,
            handler: None,
            hud: false,
        },
        out_json_utf8,
    )
}

#[no_mangle]
pub extern "C" fn winctl_sketch_open(
    ctx: *mut WinctlCtx,
    out_path_utf8: *const c_char,
    full_screen: c_int,
    timeout_ms: u32,
    out_json_utf8: *mut *mut c_char,
) -> c_int {
    if ctx.is_null() {
        return ErrorCode::InvalidInput.as_abi_status();
    }
    let ctx = unsafe { &*ctx };
    let out = cstr_opt(out_path_utf8).unwrap_or_else(|| "sketch.png".to_string());
    exec_and_return(
        ctx,
        Request::Sketch {
            out,
            full_screen: full_screen != 0,
            padding: 48,
            timeout_ms,
            handler: None,
            hud: false,
        },
        out_json_utf8,
    )
}

#[no_mangle]
pub extern "C" fn winctl_snip_open(
    ctx: *mut WinctlCtx,
    out_path_utf8: *const c_char,
    timeout_ms: u32,
    out_json_utf8: *mut *mut c_char,
) -> c_int {
    if ctx.is_null() {
        return ErrorCode::InvalidInput.as_abi_status();
    }
    let ctx = unsafe { &*ctx };
    let out = cstr_opt(out_path_utf8).unwrap_or_else(|| "snip.png".to_string());
    exec_and_return(
        ctx,
        Request::Snip {
            out,
            timeout_ms,
            chain_prompt: false,
            handler: None,
            hud: false,
        },
        out_json_utf8,
    )
}

#[no_mangle]
pub extern "C" fn winctl_pick_open(
    ctx: *mut WinctlCtx,
    copy_hex: c_int,
    timeout_ms: u32,
    out_json_utf8: *mut *mut c_char,
) -> c_int {
    if ctx.is_null() {
        return ErrorCode::InvalidInput.as_abi_status();
    }
    let ctx = unsafe { &*ctx };
    exec_and_return(
        ctx,
        Request::Pick {
            copy: copy_hex != 0,
            timeout_ms,
        },
        out_json_utf8,
    )
}

#[no_mangle]
pub extern "C" fn winctl_hud_show(
    ctx: *mut WinctlCtx,
    title_utf8: *const c_char,
    text_utf8: *const c_char,
    ttl_ms: u32,
    x: i32,
    y: i32,
) -> c_int {
    if ctx.is_null() {
        return ErrorCode::InvalidInput.as_abi_status();
    }
    let ctx = unsafe { &*ctx };
    exec_and_return(
        ctx,
        Request::Hud {
            title: cstr_opt(title_utf8).unwrap_or_else(|| "winctl".to_string()),
            text: cstr_opt(text_utf8).unwrap_or_default(),
            ttl_ms: if ttl_ms == 0 { 4500 } else { ttl_ms },
            x,
            y,
        },
        ptr::null_mut(),
    )
}

#[no_mangle]
pub extern "C" fn winctl_indicator_show(
    style_utf8: *const c_char,
    label_utf8: *const c_char,
    x: i32,
    y: i32,
    duration_ms: u32,
) -> c_int {
    let style = cstr_opt(style_utf8).unwrap_or_else(|| "mambo".to_string());
    let label = cstr_opt(label_utf8).unwrap_or_default();
    match winctl_core::overlay::run_indicator(&style, &label, x, y, duration_ms) {
        Ok(()) => 0,
        Err(e) => e.code.as_abi_status(),
    }
}
