use std::ffi::{CStr, CString, c_char, c_void};
use std::path::Path;
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};

use crate::capture::{RgbaImage, save_png};
use crate::error::{Result, WinCtlError};
use crate::input::parse_key_chord;
use crate::protocol::Rect;
use crate::registry::{
    HandlerAttempt, dispatch_handler_chain, handler_status, resolve_handler_chain,
    set_active_handler,
};
use crate::win32::{hwnd_from_u64, init_dpi_awareness, inspect_window};

/* ---------- C11 overlay_native.c FFI ---------- */

#[repr(C)]
struct RawPromptResult {
    submitted: i32,
    prev_hwnd: u64,
    cursor_x: i32,
    cursor_y: i32,
    text: [c_char; 2048],
}

#[repr(C)]
struct RawSketchResult {
    committed: i32,
    stroke_count: i32,
    crop_x: i32,
    crop_y: i32,
    crop_w: i32,
    crop_h: i32,
    vscreen_x: i32,
    vscreen_y: i32,
    vscreen_w: i32,
    vscreen_h: i32,
    rgba_buf: *mut u8,
    out_w: u32,
    out_h: u32,
}

#[repr(C)]
struct RawPickResult {
    committed: i32,
    x: i32,
    y: i32,
    r: u8,
    g: u8,
    b: u8,
    hex: [c_char; 16],
    hwnd: u64,
    title: [c_char; 256],
}

#[repr(C)]
pub struct RawHotkeySpec {
    pub id: i32,
    pub modifiers: u32,
    pub vk: u32,
}

#[repr(C)]
struct RawHotkeyPump {
    _opaque: [u8; 0],
}

type RawHotkeyCb = extern "C" fn(i32, *mut c_void);

extern "C" {
    fn winctl_overlay_hud_show(
        title_utf8: *const c_char,
        text_utf8: *const c_char,
        ttl_ms: u32,
        pos_x: i32,
        pos_y: i32,
    ) -> i32;

    fn winctl_overlay_prompt(
        header_utf8: *const c_char,
        initial_utf8: *const c_char,
        at_cursor: i32,
        timeout_ms: u32,
        out: *mut RawPromptResult,
    ) -> i32;

    fn winctl_overlay_sketch(
        full_screen: i32,
        padding: i32,
        timeout_ms: u32,
        out: *mut RawSketchResult,
    ) -> i32;

    fn winctl_overlay_snip(timeout_ms: u32, out: *mut RawSketchResult) -> i32;

    fn winctl_overlay_pick(copy_hex: i32, timeout_ms: u32, out: *mut RawPickResult) -> i32;

    fn winctl_overlay_free_buf(ptr: *mut u8);

    fn winctl_hotkey_start(
        specs: *const RawHotkeySpec,
        count: u32,
        cb: RawHotkeyCb,
        user_data: *mut c_void,
        out_registered: *mut u32,
    ) -> *mut RawHotkeyPump;

    fn winctl_hotkey_stop(pump: *mut RawHotkeyPump);

    fn winctl_indicator_run(
        style: i32,
        label_utf8: *const c_char,
        pos_x: i32,
        pos_y: i32,
        duration_ms: u32,
    ) -> i32;

    fn winctl_indicator_run_ex(
        style: i32,
        label_utf8: *const c_char,
        pos_x: i32,
        pos_y: i32,
        duration_ms: u32,
        with_tray: i32,
        action_cb: Option<RawHotkeyCb>,
        action_ud: *mut c_void,
    ) -> i32;

    fn winctl_indicator_set_handler_hooks(
        query_cb: Option<extern "C" fn(*mut c_char, i32)>,
        select_cb: Option<extern "C" fn(*const c_char)>,
    );
}

fn cbuf(buf: &[c_char]) -> String {
    unsafe { CStr::from_ptr(buf.as_ptr()).to_string_lossy().to_string() }
}

/* ---------- Public Overlay Models ---------- */

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PromptResult {
    pub submitted: bool,
    pub text: String,
    pub prev_hwnd: u64,
    pub prev_exe: String,
    pub prev_title: String,
    pub cursor: (i32, i32),
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub attachment: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub handler_used: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub handler_output: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub handler_attempts: Vec<HandlerAttempt>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SketchResult {
    pub committed: bool,
    pub chained_prompt: bool,
    pub stroke_count: i32,
    pub path: String,
    pub rect: Rect,
    pub width: u32,
    pub height: u32,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub prompt: Option<PromptResult>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnipResult {
    pub committed: bool,
    pub path: String,
    pub rect: Rect,
    pub width: u32,
    pub height: u32,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub prompt: Option<PromptResult>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PickResult {
    pub committed: bool,
    pub x: i32,
    pub y: i32,
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub hex: String,
    pub hwnd: u64,
    pub title: String,
    pub copied: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HudResult {
    pub shown: bool,
    pub title: String,
    pub ttl_ms: u32,
}

/* ---------- Operations ---------- */

pub fn show_hud(title: &str, text: &str, ttl_ms: u32, x: i32, y: i32) -> Result<HudResult> {
    init_dpi_awareness();
    let t_c = CString::new(title.replace('\0', " ")).unwrap_or_default();
    let b_c = CString::new(text.replace('\0', " ")).unwrap_or_default();
    let ok = unsafe { winctl_overlay_hud_show(t_c.as_ptr(), b_c.as_ptr(), ttl_ms, x, y) };
    if ok == 0 {
        return Err(WinCtlError::win32("failed to create native HUD window"));
    }
    Ok(HudResult {
        shown: true,
        title: title.to_string(),
        ttl_ms,
    })
}

/// Non-blocking HUD toast on its own thread (safe to call from any Win32 UI thread without WM_QUIT interference).
pub fn show_hud_async(title: &str, text: &str, ttl_ms: u32, x: i32, y: i32) {
    let t = title.to_string();
    let b = text.to_string();
    std::thread::spawn(move || {
        let _ = show_hud(&t, &b, ttl_ms, x, y);
    });
}

extern "C" fn indicator_query_handlers(out_buf: *mut c_char, out_cap: i32) {
    if out_buf.is_null() || out_cap <= 2 {
        return;
    }
    // Format: "<active_or_auto_or_none>\n<handler1>\n<handler2>\n..."
    let text = match handler_status() {
        Ok(st) => {
            let active = st.active_handler.unwrap_or_else(|| "auto".to_string());
            let mut s = active;
            for h in st.available_handlers {
                s.push('\n');
                s.push_str(&h);
            }
            s
        }
        Err(_) => "auto".to_string(),
    };
    let bytes = text.as_bytes();
    let max_copy = (out_cap as usize).saturating_sub(1).min(bytes.len());
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr() as *const c_char, out_buf, max_copy);
        *out_buf.add(max_copy) = 0;
    }
}

extern "C" fn indicator_select_handler(name_utf8: *const c_char) {
    if name_utf8.is_null() {
        return;
    }
    let name = unsafe { CStr::from_ptr(name_utf8).to_string_lossy().to_string() };
    let target = match name.as_str() {
        "" | "auto" => None,
        other => Some(other),
    };
    if let Ok(st) = set_active_handler(target) {
        let label = st.active_handler.as_deref().unwrap_or("auto");
        let chain_desc = if st.resolved_chain.is_empty() {
            "none (local only)".to_string()
        } else {
            st.resolved_chain.join(" -> ")
        };
        show_hud_async(
            "winctl · handler switched",
            &format!("Active: {label}\nChain: {chain_desc}"),
            2600,
            -1,
            -1,
        );
    }
}

pub fn install_indicator_handler_hooks() {
    unsafe {
        winctl_indicator_set_handler_hooks(
            Some(indicator_query_handlers),
            Some(indicator_select_handler),
        );
    }
}

fn split_shell_args(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    for ch in s.chars() {
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            } else {
                cur.push(ch);
            }
        } else if ch == '"' || ch == '\'' {
            quote = Some(ch);
        } else if ch.is_whitespace() {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(ch);
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn machitan_quip(phase: u8) -> &'static str {
    let idx = (crate::logging::now_ms() as usize) % 4;
    match phase {
        // Start working
        0 => [
            "Ei, ei, mun! On it~",
            "Mambo~! Leave it to me!",
            "Gotcha, Trainer! Moving right now~",
            "Okay! Giving it my best!",
        ][idx],
        // Done cleanly
        1 => [
            "Ei, ei, mun! All done~",
            "Mambo~! Finished cleanly!",
            "Hehe, nailed it, Trainer!",
            "Done and dusted! Anything else?",
        ][idx],
        // Failover done
        2 => [
            "Whoa—switched lanes, Mambo! All done~",
            "Took a detour, Trainer, but nailed it!",
            "Ei, ei, mun! Backup came through~",
            "Mambo~! Switched gears and finished!",
        ][idx],
        // Error
        _ => [
            "Uwaa~ tripped a bit! Try once more?",
            "Uh-oh, stumbled on that one, Trainer~",
            "Mambo... that didn't go through!",
            "Awaa~ hit a snag, Trainer!",
        ][idx],
    }
}

fn user_wants_reply(prompt: &str) -> bool {
    if std::env::var("WINCTL_VERBOSE_HUD")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false)
    {
        return true;
    }
    let t = prompt.trim();
    if t.ends_with('?') || t.starts_with('?') {
        return true;
    }
    let low = t.to_ascii_lowercase();
    for prefix in [
        "what ", "why ", "how ", "who ", "when ", "where ", "which ",
        "explain ", "tell ", "describe ", "summarize ", "list ", "check ",
        "say ", "ask ", "answer ", "reply ", "show me ", "status",
    ] {
        if low.starts_with(prefix) {
            return true;
        }
    }
    false
}

pub fn dispatch_prompt_payload(
    explicit_handler: Option<&str>,
    payload: &mut PromptResult,
    show_brief_hud: bool,
) -> Result<()> {
    // Fast native path: typing `/cmd ...` or `winctl ...` runs winctl directly in milliseconds
    let trimmed = payload.text.trim();
    let direct_cmd = trimmed
        .strip_prefix('/')
        .or_else(|| trimmed.strip_prefix("winctl "))
        .map(str::trim);
    if let Some(cmd_line) = direct_cmd.filter(|s| !s.is_empty()) {
        if let Ok(exe) = std::env::current_exe() {
            let args = split_shell_args(cmd_line);
            let t0 = std::time::Instant::now();
            let out = std::process::Command::new(exe)
                .arg("--no-daemon")
                .args(&args)
                .output();
            let ms = t0.elapsed().as_millis() as u64;
            match out {
                Ok(o) => {
                    let stdout_s = String::from_utf8_lossy(&o.stdout).trim().to_string();
                    let stderr_s = String::from_utf8_lossy(&o.stderr).trim().to_string();
                    let msg = if !stdout_s.is_empty() {
                        stdout_s
                    } else if !stderr_s.is_empty() {
                        stderr_s
                    } else if o.status.success() {
                        machitan_quip(1).to_string()
                    } else {
                        format!("exit code {}", o.status.code().unwrap_or(-1))
                    };
                    payload.handler_used = Some("winctl".to_string());
                    payload.handler_output = Some(msg.clone());
                    if show_brief_hud {
                        show_hud_async(&format!("Machitan ♪ ({ms}ms)"), &msg, 4500, -1, -1);
                    }
                    return Ok(());
                }
                Err(e) => {
                    let msg = format!("winctl exec error: {e}");
                    payload.handler_used = Some("winctl".to_string());
                    payload.handler_output = Some(msg.clone());
                    if show_brief_hud {
                        show_hud_async("Machitan ♪", machitan_quip(3), 4000, -1, -1);
                    }
                    return Ok(());
                }
            }
        }
    }

    let wants_reply = user_wants_reply(&payload.text);
    let resolved = resolve_handler_chain(explicit_handler).unwrap_or_default();
    if show_brief_hud && !resolved.is_empty() {
        show_hud_async("Machitan ♪", machitan_quip(0), 2200, -1, -1);
    }

    // Build native winctl desktop-control context right inside winctl (keeps registry.json CLI hooks clean & unmodified)
    let raw_mode = std::env::var("WINCTL_RAW_PROMPT")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false);
    let mut ctx_shot_path: Option<String> = None;
    let effective_prompt = if raw_mode || resolved.is_empty() {
        payload.text.clone()
    } else {
        if payload.attachment.is_none() {
            let sp = std::env::temp_dir()
                .join(format!("winctl_ctx_{}.png", crate::logging::now_ms()))
                .to_string_lossy()
                .to_string();
            if crate::capture::capture_and_save(None, &sp, 1920, None).is_ok() {
                ctx_shot_path = Some(sp);
            }
        }
        let win_summary = crate::win32::list_windows(false)
            .into_iter()
            .filter(|w| !w.title.trim().is_empty())
            .take(10)
            .map(|w| {
                format!(
                    "{} '{}' [{},{},{}x{}]",
                    w.exe, w.title, w.rect.x, w.rect.y, w.rect.w, w.rect.h
                )
            })
            .collect::<Vec<_>>()
            .join("; ");
        let exe_s = std::env::current_exe()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_else(|_| "winctl.exe".to_string());
        let att_s = payload
            .attachment
            .as_deref()
            .or(ctx_shot_path.as_deref())
            .unwrap_or("none");
        let reply_rule = if wants_reply {
            "Answer concisely in 1-2 short sentences."
        } else {
            "Work quietly—do not narrate or write explanations; output only 'ok' when finished."
        };
        format!(
            "[winctl Desktop Control]\n\
             Control the user's real Windows screen directly with mouse and keyboard using `{exe_s} --no-daemon` (also on PATH as `winctl`).\n\
             Commands: `winctl windows`, `winctl focus --title \"<t>\"`, `winctl snapshot --title \"<t>\" --interactive`, `winctl click --ref <id>`, `winctl click --x <X> --y <Y> --mode foreground --force`, `winctl type --text \"<text>\" --enter --focus --force`, `winctl key \"<chord>\" --force`, `winctl scroll --dy -300`, `winctl shot --screen -o <path>`, `winctl open <target>`, `winctl resize`.\n\
             Act directly on the visible desktop/app/VM via mouse & keyboard (`winctl`), verifying visually with `winctl shot`.\n\
             Active window: \"{}\" ({}) | Cursor: ({},{}) | Screen/Attachment: {}\n\
             Visible windows: {}\n\
             {}\n\
             Request: {}",
            payload.prev_title,
            payload.prev_exe,
            payload.cursor.0,
            payload.cursor.1,
            att_s,
            win_summary,
            reply_rule,
            payload.text
        )
    };
    let effective_att = payload.attachment.as_deref().or(ctx_shot_path.as_deref());

    let t0 = std::time::Instant::now();
    let json_in = serde_json::to_string(payload).unwrap_or_else(|_| "{}".to_string());
    let disp = dispatch_handler_chain(
        explicit_handler,
        &effective_prompt,
        effective_att,
        &payload.prev_title,
        &payload.prev_exe,
        &json_in,
    )?;
    let secs = t0.elapsed().as_secs_f32();

    payload.handler_used = disp.used_handler.clone();
    payload.handler_attempts = disp.attempts.clone();

    if let Some(ref used) = disp.used_handler {
        payload.handler_output = Some(disp.output.clone());
        if show_brief_hud {
            if wants_reply && !disp.output.is_empty() {
                let title = if disp.failover {
                    format!("Machitan ♪ · {used} (failover, {secs:.1}s)")
                } else {
                    format!("Machitan ♪ · {used} ({secs:.1}s)")
                };
                show_hud_async(&title, &disp.output, 9000, -1, -1);
            } else {
                // Silent-work mode: Machitan smalltalk quip only—no wall of text!
                let quip = if disp.failover {
                    machitan_quip(2)
                } else {
                    machitan_quip(1)
                };
                show_hud_async(&format!("Machitan ♪ ({secs:.1}s)"), quip, 3200, -1, -1);
            }
        }
    } else if !disp.attempts.is_empty() {
        let summary = disp
            .attempts
            .iter()
            .map(|a| {
                format!(
                    "{}: {}",
                    a.name,
                    a.error.as_deref().unwrap_or("failed")
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        payload.handler_output = Some(summary);
        if show_brief_hud {
            show_hud_async("Machitan ♪", machitan_quip(3), 4500, -1, -1);
        }
    } else if show_brief_hud && !payload.text.trim().is_empty() {
        show_hud_async("Machitan ♪", "Ei, ei, mun! No handler active right now~", 3500, -1, -1);
    }
    Ok(())
}

/// Show the floating Anywhere Prompt UI and return immediately upon Enter/Esc without dispatching the handler yet.
pub fn run_prompt_ui(
    header: &str,
    initial: &str,
    at_cursor: bool,
    timeout_ms: u32,
    attachment: Option<String>,
    handler: Option<&str>,
) -> Result<PromptResult> {
    init_dpi_awareness();
    let resolved_chain = resolve_handler_chain(handler).unwrap_or_default();
    let dyn_header = if resolved_chain.is_empty() {
        format!("{header}  [local]")
    } else {
        format!("{header}  [{}]", resolved_chain.join(" -> "))
    };

    let hdr_c = CString::new(dyn_header.replace('\0', " ")).unwrap_or_default();
    let init_c = CString::new(initial.replace('\0', " ")).unwrap_or_default();
    let mut raw: RawPromptResult = unsafe { std::mem::zeroed() };
    let ok = unsafe {
        winctl_overlay_prompt(
            hdr_c.as_ptr(),
            init_c.as_ptr(),
            if at_cursor { 1 } else { 0 },
            timeout_ms,
            &mut raw,
        )
    };
    if ok == 0 {
        return Err(WinCtlError::win32("failed to open native prompt overlay"));
    }

    let (prev_exe, prev_title) = if raw.prev_hwnd != 0 {
        inspect_window(hwnd_from_u64(raw.prev_hwnd))
            .map(|w| (w.exe, w.title))
            .unwrap_or_default()
    } else {
        (String::new(), String::new())
    };

    Ok(PromptResult {
        submitted: raw.submitted != 0,
        text: cbuf(&raw.text),
        prev_hwnd: raw.prev_hwnd,
        prev_exe,
        prev_title,
        cursor: (raw.cursor_x, raw.cursor_y),
        attachment,
        handler_used: None,
        handler_output: None,
        handler_attempts: Vec::new(),
    })
}

pub fn run_prompt(
    header: &str,
    initial: &str,
    at_cursor: bool,
    timeout_ms: u32,
    attachment: Option<String>,
    handler: Option<&str>,
    brief_hud: bool,
) -> Result<PromptResult> {
    let mut result = run_prompt_ui(header, initial, at_cursor, timeout_ms, attachment, handler)?;
    if result.submitted {
        dispatch_prompt_payload(handler, &mut result, brief_hud)?;
    }
    Ok(result)
}

pub fn run_sketch(
    out_path: &str,
    full_screen: bool,
    padding: i32,
    timeout_ms: u32,
    handler: Option<&str>,
    brief_hud: bool,
) -> Result<SketchResult> {
    init_dpi_awareness();
    let mut raw: RawSketchResult = unsafe { std::mem::zeroed() };
    let ok = unsafe {
        winctl_overlay_sketch(
            if full_screen { 1 } else { 0 },
            padding,
            timeout_ms,
            &mut raw,
        )
    };
    if ok == 0 {
        return Err(WinCtlError::win32("failed to open native sketch overlay"));
    }

    let committed = raw.committed > 0;
    let chained = raw.committed == 2;
    let mut saved_path = String::new();

    if committed && !raw.rgba_buf.is_null() && raw.out_w > 0 && raw.out_h > 0 {
        let len = (raw.out_w as usize) * (raw.out_h as usize) * 4;
        let data = unsafe { std::slice::from_raw_parts(raw.rgba_buf, len).to_vec() };
        unsafe { winctl_overlay_free_buf(raw.rgba_buf) };
        let img = RgbaImage {
            width: raw.out_w,
            height: raw.out_h,
            data,
        };
        save_png(&img, Path::new(out_path))?;
        saved_path = out_path.to_string();
    } else if !raw.rgba_buf.is_null() {
        unsafe { winctl_overlay_free_buf(raw.rgba_buf) };
    }

    let prompt = if chained {
        Some(run_prompt(
            "winctl · prompt on sketch",
            "",
            false,
            timeout_ms,
            Some(saved_path.clone()),
            handler,
            brief_hud,
        )?)
    } else {
        None
    };

    Ok(SketchResult {
        committed,
        chained_prompt: chained,
        stroke_count: raw.stroke_count,
        path: saved_path,
        rect: Rect {
            x: raw.crop_x,
            y: raw.crop_y,
            w: raw.crop_w,
            h: raw.crop_h,
        },
        width: raw.out_w,
        height: raw.out_h,
        prompt,
    })
}

pub fn run_snip(
    out_path: &str,
    timeout_ms: u32,
    chain_prompt: bool,
    handler: Option<&str>,
    brief_hud: bool,
) -> Result<SnipResult> {
    init_dpi_awareness();
    let mut raw: RawSketchResult = unsafe { std::mem::zeroed() };
    let ok = unsafe { winctl_overlay_snip(timeout_ms, &mut raw) };
    if ok == 0 {
        return Err(WinCtlError::win32("failed to open native snip overlay"));
    }

    let committed = raw.committed > 0;
    let mut saved_path = String::new();
    if committed && !raw.rgba_buf.is_null() && raw.out_w > 0 && raw.out_h > 0 {
        let len = (raw.out_w as usize) * (raw.out_h as usize) * 4;
        let data = unsafe { std::slice::from_raw_parts(raw.rgba_buf, len).to_vec() };
        unsafe { winctl_overlay_free_buf(raw.rgba_buf) };
        let img = RgbaImage {
            width: raw.out_w,
            height: raw.out_h,
            data,
        };
        save_png(&img, Path::new(out_path))?;
        saved_path = out_path.to_string();
    } else if !raw.rgba_buf.is_null() {
        unsafe { winctl_overlay_free_buf(raw.rgba_buf) };
    }

    let prompt = if committed && chain_prompt {
        Some(run_prompt(
            "winctl · prompt on snip",
            "",
            false,
            timeout_ms,
            Some(saved_path.clone()),
            handler,
            brief_hud,
        )?)
    } else {
        None
    };

    Ok(SnipResult {
        committed,
        path: saved_path,
        rect: Rect {
            x: raw.crop_x,
            y: raw.crop_y,
            w: raw.crop_w,
            h: raw.crop_h,
        },
        width: raw.out_w,
        height: raw.out_h,
        prompt,
    })
}

pub fn run_pick(copy_hex: bool, timeout_ms: u32) -> Result<PickResult> {
    init_dpi_awareness();
    let mut raw: RawPickResult = unsafe { std::mem::zeroed() };
    let ok = unsafe { winctl_overlay_pick(if copy_hex { 1 } else { 0 }, timeout_ms, &mut raw) };
    if ok == 0 {
        return Err(WinCtlError::win32("failed to open native eyedropper overlay"));
    }
    Ok(PickResult {
        committed: raw.committed != 0,
        x: raw.x,
        y: raw.y,
        r: raw.r,
        g: raw.g,
        b: raw.b,
        hex: cbuf(&raw.hex),
        hwnd: raw.hwnd,
        title: cbuf(&raw.title),
        copied: raw.committed != 0 && copy_hex,
    })
}

pub fn parse_indicator_style(name: &str) -> Result<i32> {
    match name.trim().to_ascii_lowercase().as_str() {
        "mambo" | "matikanetannhauser" | "tannhauser" => Ok(0),
        "crab" | "ferris" => Ok(1),
        "orb" | "cortana" | "ring" => Ok(2),
        "code" | "dev" | "bracket" => Ok(3),
        _ => Err(WinCtlError::invalid(format!(
            "unknown indicator style '{name}'; expected mambo, crab, orb, or code"
        ))),
    }
}

pub fn run_indicator(
    style: &str,
    label: &str,
    x: i32,
    y: i32,
    duration_ms: u32,
) -> Result<()> {
    init_dpi_awareness();
    install_indicator_handler_hooks();
    let style_id = parse_indicator_style(style)?;
    let lbl = CString::new(label.replace('\0', " ")).unwrap_or_default();
    let ok = unsafe { winctl_indicator_run(style_id, lbl.as_ptr(), x, y, duration_ms) };
    if ok == 0 {
        return Err(WinCtlError::win32("winctl_indicator_run failed"));
    }
    Ok(())
}

pub fn run_indicator_with_tray<F>(
    style: &str,
    label: &str,
    x: i32,
    y: i32,
    duration_ms: u32,
    with_tray: bool,
    on_action: F,
) -> Result<()>
where
    F: FnMut(i32) + Send + 'static,
{
    init_dpi_awareness();
    install_indicator_handler_hooks();
    let style_id = parse_indicator_style(style)?;
    let lbl = CString::new(label.replace('\0', " ")).unwrap_or_default();
    let st = Box::into_raw(Box::new(HotkeyCbState {
        cb: Arc::new(Mutex::new(Box::new(on_action))),
    }));
    let ok = unsafe {
        winctl_indicator_run_ex(
            style_id,
            lbl.as_ptr(),
            x,
            y,
            duration_ms,
            if with_tray { 1 } else { 0 },
            Some(hotkey_trampoline),
            st as *mut c_void,
        )
    };
    unsafe { drop(Box::from_raw(st)) };
    if ok == 0 {
        return Err(WinCtlError::win32("winctl_indicator_run_ex failed"));
    }
    Ok(())
}

/* ---------- Global Hotkey Pump ---------- */

pub fn parse_hotkey_spec(id: i32, chord: &str) -> Result<RawHotkeySpec> {
    let mut mods: u32 = 0;
    let mut key_part: Option<String> = None;
    for part in chord.split('+').map(str::trim).filter(|s| !s.is_empty()) {
        let low = part.to_ascii_lowercase();
        match low.as_str() {
            "alt" | "menu" => mods |= 0x0001,
            "ctrl" | "control" => mods |= 0x0002,
            "shift" => mods |= 0x0004,
            "win" | "super" | "meta" => mods |= 0x0008,
            _ => {
                if key_part.is_some() {
                    return Err(WinCtlError::invalid(format!(
                        "hotkey '{chord}' has multiple non-modifier keys"
                    )));
                }
                key_part = Some(low);
            }
        }
    }
    let key = key_part.ok_or_else(|| WinCtlError::invalid(format!("hotkey '{chord}' missing key")))?;
    let vks = parse_key_chord(&key)?;
    let vk = vks[0].0 as u32;
    Ok(RawHotkeySpec {
        id,
        modifiers: mods,
        vk,
    })
}

struct HotkeyCbState {
    cb: Arc<Mutex<Box<dyn FnMut(i32) + Send>>>,
}

extern "C" fn hotkey_trampoline(id: i32, ud: *mut c_void) {
    if ud.is_null() {
        return;
    }
    let st = unsafe { &*(ud as *const HotkeyCbState) };
    if let Ok(mut f) = st.cb.lock() {
        f(id);
    }
}

pub struct HotkeyHandle {
    pump: *mut RawHotkeyPump,
    cb_state: *mut HotkeyCbState,
    pub registered: u32,
}

unsafe impl Send for HotkeyHandle {}

impl HotkeyHandle {
    pub fn start<F>(specs: &[RawHotkeySpec], cb: F) -> Result<Self>
    where
        F: FnMut(i32) + Send + 'static,
    {
        if specs.is_empty() {
            return Err(WinCtlError::invalid("at least one hotkey spec is required"));
        }
        let st = Box::into_raw(Box::new(HotkeyCbState {
            cb: Arc::new(Mutex::new(Box::new(cb))),
        }));
        let mut reg = 0u32;
        let pump = unsafe {
            winctl_hotkey_start(
                specs.as_ptr(),
                specs.len() as u32,
                hotkey_trampoline,
                st as *mut c_void,
                &mut reg,
            )
        };
        if pump.is_null() {
            unsafe { drop(Box::from_raw(st)) };
            return Err(WinCtlError::win32("winctl_hotkey_start failed"));
        }
        Ok(Self {
            pump,
            cb_state: st,
            registered: reg,
        })
    }

    pub fn stop(mut self) {
        self.stop_inner();
    }

    fn stop_inner(&mut self) {
        if !self.pump.is_null() {
            unsafe { winctl_hotkey_stop(self.pump) };
            self.pump = std::ptr::null_mut();
        }
        if !self.cb_state.is_null() {
            unsafe { drop(Box::from_raw(self.cb_state)) };
            self.cb_state = std::ptr::null_mut();
        }
    }
}

impl Drop for HotkeyHandle {
    fn drop(&mut self) {
        self.stop_inner();
    }
}
