use std::ffi::{OsStr, c_void};
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::process::Command;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{BOOL, CloseHandle, HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
use windows::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetForegroundWindow, GetSystemMetrics, GetWindowRect,
    GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, HWND_TOP, IsIconic, IsWindow,
    IsWindowVisible, PostMessageW, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
    SM_YVIRTUALSCREEN, SW_MAXIMIZE, SW_MINIMIZE, SW_RESTORE, SW_SHOWNORMAL, SWP_NOMOVE,
    SWP_NOSIZE, SWP_SHOWWINDOW, SetForegroundWindow, SetWindowPos, ShowWindow, WM_CLOSE,
};

use crate::error::{ErrorCode, Result, WinCtlError};
use crate::protocol::{Rect, WindowInfo, WindowTarget};

static DPI_INIT: OnceLock<bool> = OnceLock::new();

pub fn init_dpi_awareness() -> bool {
    *DPI_INIT.get_or_init(|| unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2).is_ok()
    })
}

pub fn virtual_screen_rect() -> Rect {
    unsafe {
        Rect {
            x: GetSystemMetrics(SM_XVIRTUALSCREEN),
            y: GetSystemMetrics(SM_YVIRTUALSCREEN),
            w: GetSystemMetrics(SM_CXVIRTUALSCREEN),
            h: GetSystemMetrics(SM_CYVIRTUALSCREEN),
        }
    }
}

pub fn hwnd_from_u64(raw: u64) -> HWND {
    HWND(raw as usize as *mut c_void)
}

pub fn hwnd_to_u64(hwnd: HWND) -> u64 {
    hwnd.0 as usize as u64
}

pub fn parse_hwnd(s: &str) -> Result<u64> {
    let trimmed = s.trim();
    if let Some(hex) = trimmed.strip_prefix("0x").or_else(|| trimmed.strip_prefix("0X")) {
        u64::from_str_radix(hex, 16)
            .map_err(|_| WinCtlError::invalid(format!("invalid hex hwnd: {s}")))
    } else {
        trimmed
            .parse::<u64>()
            .map_err(|_| WinCtlError::invalid(format!("invalid hwnd: {s}")))
    }
}

pub fn is_window_valid(hwnd: u64) -> bool {
    if hwnd == 0 {
        return false;
    }
    unsafe { IsWindow(hwnd_from_u64(hwnd)).as_bool() }
}

pub fn foreground_hwnd() -> u64 {
    unsafe { hwnd_to_u64(GetForegroundWindow()) }
}

pub fn get_window_title(hwnd: HWND) -> String {
    unsafe {
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; (len as usize) + 1];
        let written = GetWindowTextW(hwnd, &mut buf);
        String::from_utf16_lossy(&buf[..written as usize])
    }
}

pub fn get_window_class(hwnd: HWND) -> String {
    unsafe {
        let mut buf = [0u16; 256];
        let written = GetClassNameW(hwnd, &mut buf);
        String::from_utf16_lossy(&buf[..written as usize])
    }
}

pub fn get_window_rect(hwnd: HWND) -> Rect {
    unsafe {
        let mut r = RECT::default();
        if GetWindowRect(hwnd, &mut r).is_ok() {
            Rect::from_ltrb(r.left, r.top, r.right, r.bottom)
        } else {
            Rect::default()
        }
    }
}

pub fn get_process_exe(pid: u32) -> String {
    if pid == 0 {
        return String::new();
    }
    unsafe {
        let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return String::new();
        };
        let mut buf = vec![0u16; 1024];
        let mut size = buf.len() as u32;
        let res = QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut size,
        );
        let _ = CloseHandle(handle);
        if res.is_ok() {
            let full = String::from_utf16_lossy(&buf[..size as usize]);
            Path::new(&full)
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or(full)
        } else {
            String::new()
        }
    }
}

pub fn is_process_elevated(pid: u32) -> bool {
    unsafe {
        let handle = if pid == std::process::id() {
            GetCurrentProcess()
        } else {
            match OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
                Ok(h) => h,
                Err(_) => return false,
            }
        };
        let should_close = pid != std::process::id();
        let mut token = windows::Win32::Foundation::HANDLE::default();
        let elevated = if OpenProcessToken(handle, TOKEN_QUERY, &mut token).is_ok() {
            let mut elev = TOKEN_ELEVATION::default();
            let mut ret_len = 0u32;
            let ok = GetTokenInformation(
                token,
                TokenElevation,
                Some(&mut elev as *mut _ as *mut c_void),
                std::mem::size_of::<TOKEN_ELEVATION>() as u32,
                &mut ret_len,
            )
            .is_ok();
            let _ = CloseHandle(token);
            ok && elev.TokenIsElevated != 0
        } else {
            false
        };
        if should_close {
            let _ = CloseHandle(handle);
        }
        elevated
    }
}

pub fn current_process_elevated() -> bool {
    is_process_elevated(std::process::id())
}

pub fn detect_framework(class_name: &str, exe: &str) -> String {
    let exe_l = exe.to_ascii_lowercase();
    let cls_l = class_name.to_ascii_lowercase();
    if cls_l.starts_with("chrome_widgetwin") {
        if matches!(
            exe_l.as_str(),
            "brave.exe" | "chrome.exe" | "msedge.exe" | "chromium.exe" | "vivaldi.exe" | "opera.exe"
        ) {
            return "chromium-browser".to_string();
        }
        return "electron-chromium".to_string();
    }
    if cls_l.contains("mozilla") {
        return "gecko-browser".to_string();
    }
    if cls_l.starts_with("hwndwrapper") {
        return "wpf".to_string();
    }
    if cls_l == "applicationframewindow" || cls_l.contains("winui") || cls_l.contains("xaml") {
        return "uwp-winui".to_string();
    }
    if cls_l.starts_with("qt") {
        return "qt".to_string();
    }
    if cls_l.contains("cascadia") || cls_l.contains("consolewindowclass") {
        return "terminal".to_string();
    }
    "win32".to_string()
}

fn is_window_cloaked(hwnd: HWND) -> bool {
    unsafe {
        let mut cloaked: u32 = 0;
        let res = DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            &mut cloaked as *mut _ as *mut c_void,
            std::mem::size_of::<u32>() as u32,
        );
        res.is_ok() && cloaked != 0
    }
}

pub fn inspect_window(hwnd: HWND) -> Option<WindowInfo> {
    let raw = hwnd_to_u64(hwnd);
    if !is_window_valid(raw) {
        return None;
    }
    unsafe {
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let title = get_window_title(hwnd);
        let class_name = get_window_class(hwnd);
        let exe = get_process_exe(pid);
        let framework = detect_framework(&class_name, &exe);
        let rect = get_window_rect(hwnd);
        let active = GetForegroundWindow() == hwnd;
        let minimized = IsIconic(hwnd).as_bool();
        let elevated = is_process_elevated(pid);
        Some(WindowInfo {
            hwnd: raw,
            hwnd_hex: format!("0x{raw:08X}"),
            pid,
            exe,
            title,
            class_name,
            framework,
            rect,
            active,
            minimized,
            elevated,
        })
    }
}

pub fn list_windows(include_all: bool) -> Vec<WindowInfo> {
    struct EnumState {
        include_all: bool,
        fg: HWND,
        out: Vec<WindowInfo>,
    }

    unsafe extern "system" fn enum_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let state = &mut *(lparam.0 as *mut EnumState);
        if !state.include_all {
            if !IsWindowVisible(hwnd).as_bool() || is_window_cloaked(hwnd) {
                return BOOL(1);
            }
        }
        let title = get_window_title(hwnd);
        if !state.include_all && title.trim().is_empty() {
            return BOOL(1);
        }
        let rect = get_window_rect(hwnd);
        let minimized = IsIconic(hwnd).as_bool();
        if !state.include_all && !minimized && (rect.w <= 1 || rect.h <= 1) {
            return BOOL(1);
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let class_name = get_window_class(hwnd);
        let exe = get_process_exe(pid);
        let framework = detect_framework(&class_name, &exe);
        let raw = hwnd_to_u64(hwnd);
        state.out.push(WindowInfo {
            hwnd: raw,
            hwnd_hex: format!("0x{raw:08X}"),
            pid,
            exe,
            title,
            class_name,
            framework,
            rect,
            active: hwnd == state.fg,
            minimized,
            elevated: is_process_elevated(pid),
        });
        BOOL(1)
    }

    let mut state = EnumState {
        include_all,
        fg: unsafe { GetForegroundWindow() },
        out: Vec::new(),
    };
    unsafe {
        let _ = EnumWindows(Some(enum_cb), LPARAM(&mut state as *mut _ as isize));
    }
    state.out
}

pub fn resolve_target(target: &WindowTarget) -> Result<WindowInfo> {
    if let Some(raw) = target.hwnd {
        return inspect_window(hwnd_from_u64(raw))
            .ok_or_else(|| WinCtlError::not_found(format!("window 0x{raw:X} not found")));
    }

    if target.title.is_none() && target.pid.is_none() && target.exe.is_none() {
        let fg = unsafe { GetForegroundWindow() };
        return inspect_window(fg)
            .ok_or_else(|| WinCtlError::not_found("no active foreground window"));
    }

    let title_needle = target.title.as_deref().map(|s| s.to_ascii_lowercase());
    let exe_needle = target.exe.as_deref().map(|s| s.to_ascii_lowercase());

    let windows = list_windows(false);
    for w in windows {
        if let Some(pid) = target.pid {
            if w.pid != pid {
                continue;
            }
        }
        if let Some(ref tn) = title_needle {
            if !w.title.to_ascii_lowercase().contains(tn) {
                continue;
            }
        }
        if let Some(ref en) = exe_needle {
            if !w.exe.to_ascii_lowercase().contains(en) {
                continue;
            }
        }
        return Ok(w);
    }

    Err(WinCtlError::not_found(format!(
        "no matching window (title={:?}, pid={:?}, exe={:?})",
        target.title, target.pid, target.exe
    )))
}

pub fn check_elevation_compat(win: &WindowInfo) -> Result<()> {
    if win.elevated && !current_process_elevated() {
        return Err(WinCtlError::new(
            ErrorCode::ElevationMismatch,
            format!(
                "target window '{}' ({}) is elevated; run winctl elevated to interact",
                win.title, win.exe
            ),
        ));
    }
    Ok(())
}

pub fn focus_window(target: &WindowTarget) -> Result<WindowInfo> {
    let win = resolve_target(target)?;
    check_elevation_compat(&win)?;
    let hwnd = hwnd_from_u64(win.hwnd);
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        let _ = SetForegroundWindow(hwnd);
    }
    Ok(inspect_window(hwnd).unwrap_or(win))
}

pub fn close_window(target: &WindowTarget) -> Result<WindowInfo> {
    let win = resolve_target(target)?;
    let hwnd = hwnd_from_u64(win.hwnd);
    unsafe {
        PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0))?;
    }
    Ok(win)
}

pub fn set_window_state(target: &WindowTarget, state: &str) -> Result<WindowInfo> {
    let win = resolve_target(target)?;
    check_elevation_compat(&win)?;
    let hwnd = hwnd_from_u64(win.hwnd);
    let cmd = match state.trim().to_ascii_lowercase().as_str() {
        "maximize" | "max" => SW_MAXIMIZE,
        "minimize" | "min" => SW_MINIMIZE,
        "restore" | "normal" => SW_RESTORE,
        _ => return Err(WinCtlError::invalid("state must be maximize, minimize, or restore")),
    };
    unsafe {
        let _ = ShowWindow(hwnd, cmd);
    }
    Ok(inspect_window(hwnd).unwrap_or(win))
}

pub fn set_window_bounds(
    target: &WindowTarget,
    x: Option<i32>,
    y: Option<i32>,
    w: Option<i32>,
    h: Option<i32>,
) -> Result<WindowInfo> {
    let win = resolve_target(target)?;
    check_elevation_compat(&win)?;
    let hwnd = hwnd_from_u64(win.hwnd);
    let has_pos = x.is_some() || y.is_some();
    let has_size = w.is_some() || h.is_some();
    let mut flags = SWP_SHOWWINDOW;
    if !has_pos {
        flags |= SWP_NOMOVE;
    }
    if !has_size {
        flags |= SWP_NOSIZE;
    }
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        SetWindowPos(
            hwnd,
            HWND_TOP,
            x.unwrap_or(win.rect.x),
            y.unwrap_or(win.rect.y),
            w.unwrap_or(win.rect.w),
            h.unwrap_or(win.rect.h),
            flags,
        )?;
    }
    Ok(inspect_window(hwnd).unwrap_or(win))
}

pub fn open_native(target: &str) -> Result<()> {
    let verb: Vec<u16> = OsStr::new("open")
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let file_w: Vec<u16> = OsStr::new(target)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let hinst = unsafe {
        ShellExecuteW(
            None,
            PCWSTR(verb.as_ptr()),
            PCWSTR(file_w.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    if (hinst.0 as isize) <= 32 {
        return Err(WinCtlError::win32(format!(
            "ShellExecuteW('open', '{target}') failed (code {})",
            hinst.0 as isize
        )));
    }
    Ok(())
}

pub fn launch_program(program: &str, args: &[String], wait_ms: u64) -> Result<WindowInfo> {
    let child = Command::new(program).args(args).spawn()?;
    let pid = child.id();
    let deadline = Instant::now() + Duration::from_millis(wait_ms.max(100));
    loop {
        let wins = list_windows(false);
        if let Some(w) = wins.into_iter().find(|w| w.pid == pid) {
            return Ok(w);
        }
        if Instant::now() >= deadline {
            return Ok(WindowInfo {
                hwnd: 0,
                hwnd_hex: "0x00000000".to_string(),
                pid,
                exe: program.to_string(),
                title: String::new(),
                class_name: String::new(),
                framework: "unknown".to_string(),
                rect: Rect::default(),
                active: false,
                minimized: false,
                elevated: false,
            });
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}
