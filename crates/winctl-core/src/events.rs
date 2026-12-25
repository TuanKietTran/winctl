use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde_json::json;

use crate::capture::{capture_window_rgba, fingerprint_delta_pct, luminance_fingerprint};
use crate::cdp::spawn_cdp_event_thread;
use crate::error::{Result, WinCtlError};
use crate::logging::now_ms;
use crate::protocol::{DesktopEvent, EventKind, Rect, WatchOptions};
use crate::win32::{get_process_exe, get_window_rect, get_window_title, hwnd_from_u64, resolve_target};

#[repr(C)]
struct RawWinEvent {
    event_id: u32,
    hwnd: u64,
    pid: u32,
    tid: u32,
    id_object: i32,
    id_child: i32,
    event_time: u32,
}

#[repr(C)]
struct WinEventPump {
    _opaque: [u8; 0],
}

type RawEventCb = extern "C" fn(*const RawWinEvent, *mut c_void);

extern "C" {
    fn winctl_pump_start(
        target_pid: u32,
        callback: RawEventCb,
        user_data: *mut c_void,
    ) -> *mut WinEventPump;
    fn winctl_pump_stop(pump: *mut WinEventPump);
}

const EVENT_SYSTEM_FOREGROUND: u32 = 0x0003;
const EVENT_SYSTEM_MOVESIZEEND: u32 = 0x000B;
const EVENT_SYSTEM_MINIMIZESTART: u32 = 0x0016;
const EVENT_SYSTEM_MINIMIZEEND: u32 = 0x0017;
const EVENT_OBJECT_CREATE: u32 = 0x8000;
const EVENT_OBJECT_DESTROY: u32 = 0x8001;
const EVENT_OBJECT_SHOW: u32 = 0x8002;
const EVENT_OBJECT_HIDE: u32 = 0x8003;
const EVENT_OBJECT_FOCUS: u32 = 0x8005;
const EVENT_OBJECT_NAMECHANGE: u32 = 0x800C;
const EVENT_OBJECT_VALUECHANGE: u32 = 0x800E;

fn map_event_kind(event_id: u32) -> Option<EventKind> {
    match event_id {
        EVENT_SYSTEM_FOREGROUND => Some(EventKind::Foreground),
        EVENT_OBJECT_FOCUS => Some(EventKind::Focus),
        EVENT_OBJECT_CREATE => Some(EventKind::Create),
        EVENT_OBJECT_DESTROY => Some(EventKind::Destroy),
        EVENT_OBJECT_SHOW => Some(EventKind::Show),
        EVENT_OBJECT_HIDE => Some(EventKind::Hide),
        EVENT_OBJECT_NAMECHANGE => Some(EventKind::Title),
        EVENT_OBJECT_VALUECHANGE => Some(EventKind::Value),
        EVENT_SYSTEM_MOVESIZEEND => Some(EventKind::MoveSize),
        EVENT_SYSTEM_MINIMIZESTART => Some(EventKind::Minimize),
        EVENT_SYSTEM_MINIMIZEEND => Some(EventKind::Restore),
        _ => None,
    }
}

struct PumpContext {
    filter_hwnd: u64,
    filter_title: Option<String>,
    event_mask: u32,
    debounce_ms: u64,
    last_emit: Mutex<HashMap<(u64, u32), Instant>>,
    seq: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
    emit: Arc<Mutex<Box<dyn FnMut(DesktopEvent) + Send>>>,
}

extern "C" fn raw_event_trampoline(raw: *const RawWinEvent, user_data: *mut c_void) {
    if raw.is_null() || user_data.is_null() {
        return;
    }
    let raw = unsafe { &*raw };
    let ctx = unsafe { &*(user_data as *const PumpContext) };
    if ctx.stop.load(Ordering::Relaxed) {
        return;
    }

    let Some(kind) = map_event_kind(raw.event_id) else {
        return;
    };

    if ctx.event_mask != 0 && (ctx.event_mask & kind.mask_bit()) == 0 {
        return;
    }

    if ctx.filter_hwnd != 0 && raw.hwnd != ctx.filter_hwnd {
        return;
    }

    // Filter out noisy cursor/caret non-window child object spam for create/show/hide
    if matches!(
        kind,
        EventKind::Create | EventKind::Destroy | EventKind::Show | EventKind::Hide
    ) && raw.id_object != 0
    {
        return;
    }

    let hwnd_h = hwnd_from_u64(raw.hwnd);
    let title = if raw.hwnd != 0 {
        get_window_title(hwnd_h)
    } else {
        String::new()
    };

    if let Some(ref needle) = ctx.filter_title {
        if !title.to_ascii_lowercase().contains(needle) {
            return;
        }
    }

    if ctx.debounce_ms > 0 {
        if let Ok(mut map) = ctx.last_emit.lock() {
            let now = Instant::now();
            let k = (raw.hwnd, raw.event_id);
            if let Some(prev) = map.get(&k) {
                if now.duration_since(*prev).as_millis() < ctx.debounce_ms as u128 {
                    return;
                }
            }
            map.insert(k, now);
            if map.len() > 512 {
                map.clear();
            }
        }
    }

    let rect = if raw.hwnd != 0 {
        get_window_rect(hwnd_h)
    } else {
        Rect::default()
    };
    let exe = if raw.pid != 0 {
        get_process_exe(raw.pid)
    } else {
        String::new()
    };

    let ev = DesktopEvent {
        seq: ctx.seq.fetch_add(1, Ordering::Relaxed) + 1,
        ts_ms: now_ms(),
        kind,
        hwnd: raw.hwnd,
        pid: raw.pid,
        tid: raw.tid,
        id_object: raw.id_object,
        id_child: raw.id_child,
        title,
        exe,
        rect,
        detail: None,
    };

    if let Ok(mut cb) = ctx.emit.lock() {
        cb(ev);
    }
}

pub struct EventStreamHandle {
    pump: *mut WinEventPump,
    pump_ctx: *mut PumpContext,
    stop: Arc<AtomicBool>,
    frame_thread: Option<JoinHandle<()>>,
    cdp_thread: Option<JoinHandle<()>>,
}

unsafe impl Send for EventStreamHandle {}

impl EventStreamHandle {
    pub fn start<F>(opts: WatchOptions, callback: F) -> Result<Self>
    where
        F: FnMut(DesktopEvent) + Send + 'static,
    {
        let resolved_win = if opts.target.hwnd.is_some()
            || opts.target.title.is_some()
            || opts.target.pid.is_some()
            || opts.target.exe.is_some()
        {
            resolve_target(&opts.target).ok()
        } else {
            None
        };

        let filter_hwnd = opts
            .target
            .hwnd
            .or_else(|| resolved_win.as_ref().map(|w| w.hwnd))
            .unwrap_or(0);
        let filter_pid = opts
            .target
            .pid
            .or_else(|| resolved_win.as_ref().map(|w| w.pid))
            .unwrap_or(0);
        let filter_title = if filter_hwnd == 0 {
            opts.target.title.as_ref().map(|s| s.to_ascii_lowercase())
        } else {
            None
        };

        let stop = Arc::new(AtomicBool::new(false));
        let seq = Arc::new(AtomicU64::new(0));
        let emit: Arc<Mutex<Box<dyn FnMut(DesktopEvent) + Send>>> =
            Arc::new(Mutex::new(Box::new(callback)));

        let ctx_box = Box::new(PumpContext {
            filter_hwnd,
            filter_title,
            event_mask: opts.event_mask,
            debounce_ms: opts.debounce_ms,
            last_emit: Mutex::new(HashMap::new()),
            seq: seq.clone(),
            stop: stop.clone(),
            emit: emit.clone(),
        });
        let pump_ctx = Box::into_raw(ctx_box);

        let pump = unsafe { winctl_pump_start(filter_pid, raw_event_trampoline, pump_ctx as *mut c_void) };
        if pump.is_null() {
            unsafe {
                drop(Box::from_raw(pump_ctx));
            }
            return Err(WinCtlError::win32("winctl_pump_start (SetWinEventHook) failed"));
        }

        // Optional visual delta stream (luminance-fingerprint gated)
        let frame_thread = if opts.frame_ms > 0 {
            if let Some(win_info) = resolved_win {
                let stop_f = stop.clone();
                let seq_f = seq.clone();
                let emit_f = emit.clone();
                let interval = Duration::from_millis(opts.frame_ms.max(33));
                Some(
                    thread::Builder::new()
                        .name("winctl-frame-stream".to_string())
                        .spawn(move || {
                            let mut prev_fp: Option<[u8; 64 * 36]> = None;
                            while !stop_f.load(Ordering::Relaxed) {
                                if let Ok((img, _)) = capture_window_rgba(&win_info) {
                                    let fp = luminance_fingerprint(&img);
                                    let delta = prev_fp
                                        .as_ref()
                                        .map(|p| fingerprint_delta_pct(p, &fp))
                                        .unwrap_or(100.0);
                                    if delta >= 0.8 {
                                        prev_fp = Some(fp);
                                        let ev = DesktopEvent {
                                            seq: seq_f.fetch_add(1, Ordering::Relaxed) + 1,
                                            ts_ms: now_ms(),
                                            kind: EventKind::Frame,
                                            hwnd: win_info.hwnd,
                                            pid: win_info.pid,
                                            tid: 0,
                                            id_object: 0,
                                            id_child: 0,
                                            title: win_info.title.clone(),
                                            exe: win_info.exe.clone(),
                                            rect: win_info.rect,
                                            detail: Some(json!({
                                                "delta_pct": (delta * 100.0).round() / 100.0,
                                                "width": img.width,
                                                "height": img.height
                                            })),
                                        };
                                        if let Ok(mut cb) = emit_f.lock() {
                                            cb(ev);
                                        }
                                    }
                                }
                                thread::sleep(interval);
                            }
                        })
                        .map_err(|e| WinCtlError::win32(format!("frame thread spawn failed: {e}")))?,
                )
            } else {
                None
            }
        } else {
            None
        };

        let cdp_thread = if let Some(cdp_url) = opts.target.cdp.clone() {
            Some(spawn_cdp_event_thread(
                cdp_url,
                stop.clone(),
                seq.clone(),
                emit.clone(),
            )?)
        } else {
            None
        };

        Ok(Self {
            pump,
            pump_ctx,
            stop,
            frame_thread,
            cdp_thread,
        })
    }

    pub fn stop(mut self) {
        self.stop_inner();
    }

    fn stop_inner(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if !self.pump.is_null() {
            unsafe {
                winctl_pump_stop(self.pump);
            }
            self.pump = std::ptr::null_mut();
        }
        if let Some(h) = self.frame_thread.take() {
            let _ = h.join();
        }
        if let Some(h) = self.cdp_thread.take() {
            let _ = h.join();
        }
        if !self.pump_ctx.is_null() {
            unsafe {
                drop(Box::from_raw(self.pump_ctx));
            }
            self.pump_ctx = std::ptr::null_mut();
        }
    }
}

impl Drop for EventStreamHandle {
    fn drop(&mut self) {
        self.stop_inner();
    }
}

pub fn probe_winevent_health() -> bool {
    let stop = Arc::new(AtomicBool::new(false));
    let opts = WatchOptions::default();
    let stop_c = stop.clone();
    match EventStreamHandle::start(opts, move |_| {
        stop_c.store(true, Ordering::Relaxed);
    }) {
        Ok(h) => {
            h.stop();
            true
        }
        Err(_) => false,
    }
}
