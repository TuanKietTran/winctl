use std::thread;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{LPARAM, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYEVENTF_KEYUP,
    KEYEVENTF_UNICODE, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP,
    MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN,
    MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, MOUSEINPUT, SendInput,
    VIRTUAL_KEY, VK_BACK, VK_CONTROL, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_F1, VK_F2, VK_F3,
    VK_F4, VK_F5, VK_F6, VK_F7, VK_F8, VK_F9, VK_F10, VK_F11, VK_F12, VK_HOME, VK_INSERT,
    VK_LCONTROL, VK_LEFT, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_MENU, VK_NEXT, VK_PRIOR, VK_RCONTROL,
    VK_RETURN, VK_RIGHT, VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SHIFT, VK_SPACE, VK_TAB, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    PostMessageW, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP,
    WM_MOUSEWHEEL, WM_RBUTTONDOWN, WM_RBUTTONUP,
};

use crate::error::{ErrorCode, Result, WinCtlError};
use crate::protocol::{ActionResult, MouseButton, Rect};
use crate::win32::{foreground_hwnd, hwnd_from_u64, virtual_screen_rect};

pub fn normalize_virtual_coords(x: i32, y: i32, vscreen: Rect) -> (i32, i32) {
    let w = vscreen.w.max(1) as f64;
    let h = vscreen.h.max(1) as f64;
    let nx = (((x - vscreen.x) as f64) * 65535.0 / (w - 1.0).max(1.0)).round() as i32;
    let ny = (((y - vscreen.y) as f64) * 65535.0 / (h - 1.0).max(1.0)).round() as i32;
    (nx.clamp(0, 65535), ny.clamp(0, 65535))
}

pub fn check_no_physical_modifiers(force: bool) -> Result<()> {
    if force {
        return Ok(());
    }
    let mods = [
        (VK_LCONTROL, "LControl"),
        (VK_RCONTROL, "RControl"),
        (VK_LSHIFT, "LShift"),
        (VK_RSHIFT, "RShift"),
        (VK_LMENU, "LAlt"),
        (VK_RMENU, "RAlt"),
        (VK_LWIN, "LWin"),
        (VK_RWIN, "RWin"),
    ];
    let held: Vec<&str> = mods
        .iter()
        .filter(|(vk, _)| unsafe { (GetAsyncKeyState(vk.0 as i32) as u16 & 0x8000) != 0 })
        .map(|(_, name)| *name)
        .collect();
    if !held.is_empty() {
        return Err(WinCtlError::new(
            ErrorCode::ModifiersHeld,
            format!("physical modifier keys held: {}", held.join(", ")),
        ));
    }
    Ok(())
}

pub fn verify_foreground(expected_hwnd: u64) -> Result<()> {
    if expected_hwnd == 0 {
        return Ok(());
    }
    let actual = foreground_hwnd();
    if actual != expected_hwnd {
        return Err(WinCtlError::new(
            ErrorCode::FocusLost,
            format!("expected foreground 0x{expected_hwnd:X}, actual 0x{actual:X}"),
        ));
    }
    Ok(())
}

fn make_lparam_point(x: i32, y: i32) -> LPARAM {
    let lx = (x as i16 as u16) as usize;
    let ly = ((y as i16 as u16) as usize) << 16;
    LPARAM((lx | ly) as isize)
}

pub fn background_click(
    hwnd: u64,
    screen_x: i32,
    screen_y: i32,
    button: MouseButton,
    double: bool,
    target_ref: Option<String>,
) -> Result<ActionResult> {
    let start = Instant::now();
    let h = hwnd_from_u64(hwnd);
    let mut pt = POINT {
        x: screen_x,
        y: screen_y,
    };
    unsafe {
        if !ScreenToClient(h, &mut pt).as_bool() {
            return Err(WinCtlError::win32("ScreenToClient failed"));
        }
        let lp = make_lparam_point(pt.x, pt.y);
        let (down_msg, up_msg, wflag) = match button {
            MouseButton::Left => (WM_LBUTTONDOWN, WM_LBUTTONUP, 0x0001usize),
            MouseButton::Right => (WM_RBUTTONDOWN, WM_RBUTTONUP, 0x0002usize),
            MouseButton::Middle => (WM_MBUTTONDOWN, WM_MBUTTONUP, 0x0010usize),
        };
        PostMessageW(h, down_msg, WPARAM(wflag), lp)?;
        PostMessageW(h, up_msg, WPARAM(0), lp)?;
        if double && button == MouseButton::Left {
            PostMessageW(h, WM_LBUTTONDBLCLK, WPARAM(wflag), lp)?;
            PostMessageW(h, WM_LBUTTONUP, WPARAM(0), lp)?;
        }
    }
    Ok(ActionResult {
        ok: true,
        action: if double { "double_click" } else { "click" }.to_string(),
        tier: "win32:post_message".to_string(),
        hwnd,
        target_ref,
        point: Some((screen_x, screen_y)),
        elapsed_ms: start.elapsed().as_millis() as u64,
        note: None,
    })
}

pub fn background_scroll(
    hwnd: u64,
    screen_x: i32,
    screen_y: i32,
    dy: i32,
    target_ref: Option<String>,
) -> Result<ActionResult> {
    let start = Instant::now();
    let h = hwnd_from_u64(hwnd);
    let delta_hi = ((dy as i16 as u16) as usize) << 16;
    let lp = make_lparam_point(screen_x, screen_y);
    unsafe {
        PostMessageW(h, WM_MOUSEWHEEL, WPARAM(delta_hi), lp)?;
    }
    Ok(ActionResult {
        ok: true,
        action: "scroll".to_string(),
        tier: "win32:post_message".to_string(),
        hwnd,
        target_ref,
        point: Some((screen_x, screen_y)),
        elapsed_ms: start.elapsed().as_millis() as u64,
        note: None,
    })
}

fn send_inputs(inputs: &[INPUT]) -> Result<()> {
    if inputs.is_empty() {
        return Ok(());
    }
    let sent = unsafe { SendInput(inputs, std::mem::size_of::<INPUT>() as i32) };
    if sent as usize != inputs.len() {
        return Err(WinCtlError::win32(format!(
            "SendInput delivered {sent}/{} events (UIPI or blocked desktop)",
            inputs.len()
        )));
    }
    Ok(())
}

fn mouse_input(dx: i32, dy: i32, data: u32, flags: windows::Win32::UI::Input::KeyboardAndMouse::MOUSE_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy,
                mouseData: data,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn key_vk_input(vk: VIRTUAL_KEY, key_up: bool) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: 0,
                dwFlags: if key_up {
                    KEYEVENTF_KEYUP
                } else {
                    Default::default()
                },
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn key_unicode_input(code_unit: u16, key_up: bool) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(0),
                wScan: code_unit,
                dwFlags: if key_up {
                    KEYEVENTF_UNICODE | KEYEVENTF_KEYUP
                } else {
                    KEYEVENTF_UNICODE
                },
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

pub fn foreground_click(
    hwnd: u64,
    x: i32,
    y: i32,
    button: MouseButton,
    double: bool,
    force: bool,
    target_ref: Option<String>,
) -> Result<ActionResult> {
    let start = Instant::now();
    check_no_physical_modifiers(force)?;
    let (nx, ny) = normalize_virtual_coords(x, y, virtual_screen_rect());
    let (down, up) = match button {
        MouseButton::Left => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
        MouseButton::Right => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
        MouseButton::Middle => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP),
    };
    let abs = MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK | MOUSEEVENTF_MOVE;
    let mut seq = vec![
        mouse_input(nx, ny, 0, abs),
        mouse_input(nx, ny, 0, abs | down),
        mouse_input(nx, ny, 0, abs | up),
    ];
    if double {
        seq.push(mouse_input(nx, ny, 0, abs | down));
        seq.push(mouse_input(nx, ny, 0, abs | up));
    }
    send_inputs(&seq)?;
    Ok(ActionResult {
        ok: true,
        action: if double { "double_click" } else { "click" }.to_string(),
        tier: "win32:send_input".to_string(),
        hwnd,
        target_ref,
        point: Some((x, y)),
        elapsed_ms: start.elapsed().as_millis() as u64,
        note: None,
    })
}

pub fn foreground_scroll(
    hwnd: u64,
    x: i32,
    y: i32,
    dy: i32,
    force: bool,
    target_ref: Option<String>,
) -> Result<ActionResult> {
    let start = Instant::now();
    check_no_physical_modifiers(force)?;
    let (nx, ny) = normalize_virtual_coords(x, y, virtual_screen_rect());
    let abs = MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK | MOUSEEVENTF_MOVE;
    send_inputs(&[
        mouse_input(nx, ny, 0, abs),
        mouse_input(0, 0, dy as u32, MOUSEEVENTF_WHEEL),
    ])?;
    Ok(ActionResult {
        ok: true,
        action: "scroll".to_string(),
        tier: "win32:send_input".to_string(),
        hwnd,
        target_ref,
        point: Some((x, y)),
        elapsed_ms: start.elapsed().as_millis() as u64,
        note: None,
    })
}

pub fn foreground_drag(
    hwnd: u64,
    from_x: i32,
    from_y: i32,
    to_x: i32,
    to_y: i32,
    duration_ms: u64,
    force: bool,
) -> Result<ActionResult> {
    let start = Instant::now();
    check_no_physical_modifiers(force)?;
    let vscreen = virtual_screen_rect();
    let abs = MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK | MOUSEEVENTF_MOVE;
    let (sx, sy) = normalize_virtual_coords(from_x, from_y, vscreen);
    send_inputs(&[
        mouse_input(sx, sy, 0, abs),
        mouse_input(sx, sy, 0, abs | MOUSEEVENTF_LEFTDOWN),
    ])?;

    let steps = (duration_ms / 16).clamp(2, 60);
    let step_delay = Duration::from_millis((duration_ms / steps).max(1));
    let mut step_err: Option<WinCtlError> = None;

    for i in 1..=steps {
        let t = i as f64 / steps as f64;
        let cx = from_x + ((to_x - from_x) as f64 * t).round() as i32;
        let cy = from_y + ((to_y - from_y) as f64 * t).round() as i32;
        let (nx, ny) = normalize_virtual_coords(cx, cy, vscreen);
        if let Err(e) = send_inputs(&[mouse_input(nx, ny, 0, abs)]) {
            step_err = Some(e);
            break;
        }
        thread::sleep(step_delay);
    }

    let (ex, ey) = normalize_virtual_coords(to_x, to_y, vscreen);
    let _ = send_inputs(&[mouse_input(ex, ey, 0, abs | MOUSEEVENTF_LEFTUP)]);
    if let Some(e) = step_err {
        return Err(e);
    }

    Ok(ActionResult {
        ok: true,
        action: "drag".to_string(),
        tier: "win32:send_input".to_string(),
        hwnd,
        target_ref: None,
        point: Some((to_x, to_y)),
        elapsed_ms: start.elapsed().as_millis() as u64,
        note: None,
    })
}

pub fn foreground_type_unicode(
    expected_hwnd: u64,
    text: &str,
    clear_first: bool,
    press_enter: bool,
    force: bool,
    target_ref: Option<String>,
) -> Result<ActionResult> {
    let start = Instant::now();
    check_no_physical_modifiers(force)?;
    verify_foreground(expected_hwnd)?;

    if clear_first {
        foreground_key_chord(expected_hwnd, "ctrl+a", force)?;
        foreground_key_chord(expected_hwnd, "delete", force)?;
    }

    let units: Vec<u16> = text.encode_utf16().collect();
    if units.len() > 8192 {
        return Err(WinCtlError::invalid("type text exceeds 8192 UTF-16 units"));
    }

    for chunk in units.chunks(64) {
        verify_foreground(expected_hwnd)?;
        let mut batch = Vec::with_capacity(chunk.len() * 2);
        for &u in chunk {
            if u == b'\n' as u16 {
                batch.push(key_vk_input(VK_RETURN, false));
                batch.push(key_vk_input(VK_RETURN, true));
            } else if u == b'\r' as u16 {
                continue;
            } else {
                batch.push(key_unicode_input(u, false));
                batch.push(key_unicode_input(u, true));
            }
        }
        send_inputs(&batch)?;
    }

    if press_enter {
        verify_foreground(expected_hwnd)?;
        send_inputs(&[
            key_vk_input(VK_RETURN, false),
            key_vk_input(VK_RETURN, true),
        ])?;
    }

    Ok(ActionResult {
        ok: true,
        action: "type".to_string(),
        tier: "win32:send_input".to_string(),
        hwnd: expected_hwnd,
        target_ref,
        point: None,
        elapsed_ms: start.elapsed().as_millis() as u64,
        note: None,
    })
}

pub fn parse_key_chord(chord: &str) -> Result<Vec<VIRTUAL_KEY>> {
    let parts: Vec<&str> = chord
        .split('+')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if parts.is_empty() {
        return Err(WinCtlError::invalid("empty key chord"));
    }
    let mut keys = Vec::with_capacity(parts.len());
    for part in parts {
        let vk = match part.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => VK_CONTROL,
            "shift" => VK_SHIFT,
            "alt" | "menu" => VK_MENU,
            "win" | "meta" | "super" => VK_LWIN,
            "enter" | "return" => VK_RETURN,
            "esc" | "escape" => VK_ESCAPE,
            "tab" => VK_TAB,
            "space" => VK_SPACE,
            "backspace" | "bs" => VK_BACK,
            "del" | "delete" => VK_DELETE,
            "ins" | "insert" => VK_INSERT,
            "home" => VK_HOME,
            "end" => VK_END,
            "pgup" | "pageup" => VK_PRIOR,
            "pgdn" | "pagedown" => VK_NEXT,
            "up" => VK_UP,
            "down" => VK_DOWN,
            "left" => VK_LEFT,
            "right" => VK_RIGHT,
            "f1" => VK_F1,
            "f2" => VK_F2,
            "f3" => VK_F3,
            "f4" => VK_F4,
            "f5" => VK_F5,
            "f6" => VK_F6,
            "f7" => VK_F7,
            "f8" => VK_F8,
            "f9" => VK_F9,
            "f10" => VK_F10,
            "f11" => VK_F11,
            "f12" => VK_F12,
            s if s.len() == 1 => {
                let b = s.as_bytes()[0].to_ascii_uppercase();
                if b.is_ascii_alphanumeric() {
                    VIRTUAL_KEY(b as u16)
                } else {
                    return Err(WinCtlError::invalid(format!("unsupported key '{part}'")));
                }
            }
            _ => return Err(WinCtlError::invalid(format!("unknown key '{part}'"))),
        };
        keys.push(vk);
    }
    Ok(keys)
}

pub fn foreground_key_chord(expected_hwnd: u64, chord: &str, force: bool) -> Result<ActionResult> {
    let start = Instant::now();
    check_no_physical_modifiers(force)?;
    verify_foreground(expected_hwnd)?;
    let keys = parse_key_chord(chord)?;
    let mut seq = Vec::with_capacity(keys.len() * 2);
    for &vk in &keys {
        seq.push(key_vk_input(vk, false));
    }
    for &vk in keys.iter().rev() {
        seq.push(key_vk_input(vk, true));
    }
    send_inputs(&seq)?;
    Ok(ActionResult {
        ok: true,
        action: "key".to_string(),
        tier: "win32:send_input".to_string(),
        hwnd: expected_hwnd,
        target_ref: None,
        point: None,
        elapsed_ms: start.elapsed().as_millis() as u64,
        note: Some(chord.to_string()),
    })
}
