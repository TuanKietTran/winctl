use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Write};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{FromRawHandle, OwnedHandle, RawHandle};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, ERROR_PIPE_CONNECTED, HANDLE, INVALID_HANDLE_VALUE};
use windows::Win32::Storage::FileSystem::{FlushFileBuffers, PIPE_ACCESS_DUPLEX};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE,
    PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT, WaitNamedPipeW,
};
use windows::Win32::System::Threading::{
    CreateProcessW, PROCESS_CREATION_FLAGS, PROCESS_INFORMATION, STARTUPINFOW,
};

use winctl_core::engine::Engine;
use winctl_core::error::{ErrorCode, Result, WinCtlError};
use winctl_core::logging::append_audit;
use winctl_core::protocol::{DaemonStatus, DesktopEvent, Request, Response, WatchOptions};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const DETACHED_PROCESS: u32 = 0x0000_0008;

pub fn default_pipe_name() -> String {
    if let Ok(custom) = std::env::var("WINCTL_PIPE") {
        if !custom.trim().is_empty() {
            return normalize_pipe_name(&custom);
        }
    }
    let user = std::env::var("USERNAME").unwrap_or_else(|_| "user".to_string());
    let clean: String = user
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    format!(r"\\.\pipe\winctl-{clean}")
}

pub fn normalize_pipe_name(name: &str) -> String {
    if name.starts_with(r"\\.\pipe\") {
        name.to_string()
    } else {
        format!(r"\\.\pipe\{name}")
    }
}

fn to_wide_null(s: &str) -> Vec<u16> {
    std::ffi::OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

pub fn run_daemon(pipe_name: &str, idle_secs: u64) -> Result<()> {
    let pipe = normalize_pipe_name(pipe_name);
    let engine = Arc::new(Engine::new("daemon")?);
    let started = Instant::now();
    let shutdown = Arc::new(AtomicBool::new(false));
    let requests = Arc::new(AtomicU64::new(0));
    let active_streams = Arc::new(AtomicUsize::new(0));
    let last_activity_ms = Arc::new(AtomicU64::new(0));

    append_audit(
        "daemon",
        "daemon_start",
        true,
        0,
        Some(format!("pipe={pipe} idle_secs={idle_secs}")),
        None,
    );

    if idle_secs > 0 {
        let sd = shutdown.clone();
        let last = last_activity_ms.clone();
        let streams = active_streams.clone();
        let pipe_wake = pipe.clone();
        thread::spawn(move || loop {
            thread::sleep(Duration::from_secs(2));
            if sd.load(Ordering::Relaxed) {
                break;
            }
            if streams.load(Ordering::Relaxed) > 0 {
                last.store(started.elapsed().as_millis() as u64, Ordering::Relaxed);
                continue;
            }
            let now = started.elapsed().as_millis() as u64;
            let prev = last.load(Ordering::Relaxed);
            if now.saturating_sub(prev) >= idle_secs * 1000 {
                sd.store(true, Ordering::SeqCst);
                let _ = OpenOptions::new().read(true).write(true).open(&pipe_wake);
                break;
            }
        });
    }

    let wide = to_wide_null(&pipe);

    while !shutdown.load(Ordering::Relaxed) {
        let handle = unsafe {
            CreateNamedPipeW(
                PCWSTR(wide.as_ptr()),
                PIPE_ACCESS_DUPLEX,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                PIPE_UNLIMITED_INSTANCES,
                65536,
                65536,
                0,
                None,
            )
        };
        if handle == INVALID_HANDLE_VALUE || handle.is_invalid() {
            return Err(WinCtlError::ipc(format!("CreateNamedPipeW failed for {pipe}")));
        }

        let connected = unsafe {
            match ConnectNamedPipe(handle, None) {
                Ok(()) => true,
                Err(e) if e.code() == ERROR_PIPE_CONNECTED.to_hresult() => true,
                Err(_) => false,
            }
        };

        if shutdown.load(Ordering::Relaxed) {
            unsafe {
                let _ = DisconnectNamedPipe(handle);
                let _ = windows::Win32::Foundation::CloseHandle(handle);
            }
            break;
        }

        if !connected {
            unsafe {
                let _ = windows::Win32::Foundation::CloseHandle(handle);
            }
            continue;
        }

        last_activity_ms.store(started.elapsed().as_millis() as u64, Ordering::Relaxed);

        let eng = engine.clone();
        let sd = shutdown.clone();
        let reqs = requests.clone();
        let streams = active_streams.clone();
        let pipe_copy = pipe.clone();
        let raw_h = handle.0 as usize;

        thread::spawn(move || {
            let h = HANDLE(raw_h as *mut std::ffi::c_void);
            handle_client(h, &eng, &sd, &reqs, &streams, &pipe_copy, started);
        });
    }

    append_audit(
        "daemon",
        "daemon_stop",
        true,
        started.elapsed().as_millis() as u64,
        Some(format!("requests={}", requests.load(Ordering::Relaxed))),
        None,
    );
    Ok(())
}

fn handle_client(
    handle: HANDLE,
    engine: &Arc<Engine>,
    shutdown: &Arc<AtomicBool>,
    requests: &Arc<AtomicU64>,
    active_streams: &Arc<AtomicUsize>,
    pipe_name: &str,
    started: Instant,
) {
    let owned = unsafe { OwnedHandle::from_raw_handle(handle.0 as RawHandle) };
    let mut file = std::fs::File::from(owned);

    let mut line = String::new();
    {
        let mut reader = BufReader::new(&file);
        if reader.read_line(&mut line).is_err() || line.trim().is_empty() {
            unsafe {
                let _ = DisconnectNamedPipe(handle);
            }
            return;
        }
    }

    requests.fetch_add(1, Ordering::Relaxed);

    let req: Request = match serde_json::from_str(line.trim()) {
        Ok(r) => r,
        Err(e) => {
            let resp = Response::err(ErrorCode::InvalidInput, format!("invalid request JSON: {e}"));
            let _ = write_json_line(&mut file, &resp);
            unsafe {
                let _ = FlushFileBuffers(handle);
                let _ = DisconnectNamedPipe(handle);
            }
            return;
        }
    };

    match req {
        Request::Status => {
            let (snaps, refs) = engine.cache_stats();
            let status = DaemonStatus {
                running: true,
                pid: std::process::id(),
                pipe: pipe_name.to_string(),
                uptime_secs: started.elapsed().as_secs(),
                requests_served: requests.load(Ordering::Relaxed),
                cached_snapshots: snaps,
                cached_refs: refs,
                active_streams: active_streams.load(Ordering::Relaxed),
            };
            let _ = write_json_line(&mut file, &Response::ok(status));
        }
        Request::Shutdown => {
            let _ = write_json_line(&mut file, &Response::ok(serde_json::json!({ "shutdown": true })));
            shutdown.store(true, Ordering::SeqCst);
            let _ = OpenOptions::new().read(true).write(true).open(pipe_name);
        }
        Request::Watch { opts } => {
            active_streams.fetch_add(1, Ordering::Relaxed);
            handle_watch_stream(&mut file, engine, opts, shutdown);
            active_streams.fetch_sub(1, Ordering::Relaxed);
        }
        other => {
            let resp = engine.execute(other);
            let _ = write_json_line(&mut file, &resp);
        }
    }

    unsafe {
        let _ = FlushFileBuffers(handle);
        let _ = DisconnectNamedPipe(handle);
    }
}

fn handle_watch_stream(
    file: &mut std::fs::File,
    engine: &Arc<Engine>,
    opts: WatchOptions,
    shutdown: &Arc<AtomicBool>,
) {
    let max_events = opts.max_events;
    let deadline = opts
        .duration_ms
        .map(|ms| Instant::now() + Duration::from_millis(ms));

    let (tx, rx) = mpsc::channel::<DesktopEvent>();
    let stream = match engine.start_watch(opts, move |ev| {
        let _ = tx.send(ev);
    }) {
        Ok(s) => s,
        Err(e) => {
            let _ = write_json_line(file, &Response::err(e.code, e.message));
            return;
        }
    };

    let mut emitted = 0u64;
    while !shutdown.load(Ordering::Relaxed) {
        if let Some(dl) = deadline {
            if Instant::now() >= dl {
                break;
            }
        }
        let wait = deadline
            .map(|dl| dl.saturating_duration_since(Instant::now()).min(Duration::from_millis(100)))
            .unwrap_or_else(|| Duration::from_millis(100));

        match rx.recv_timeout(wait) {
            Ok(ev) => {
                if write_json_line(file, &ev).is_err() {
                    break;
                }
                emitted += 1;
                if let Some(max) = max_events {
                    if emitted >= max {
                        break;
                    }
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }

    stream.stop();
}

fn write_json_line<T: serde::Serialize>(file: &mut std::fs::File, val: &T) -> std::io::Result<()> {
    let mut line = serde_json::to_string(val).unwrap_or_else(|_| "{}".to_string());
    line.push('\n');
    file.write_all(line.as_bytes())?;
    file.flush()
}

pub fn connect_pipe(pipe_name: &str) -> std::io::Result<std::fs::File> {
    let pipe = normalize_pipe_name(pipe_name);
    let wide = to_wide_null(&pipe);
    let deadline = Instant::now() + Duration::from_millis(1500);
    loop {
        match OpenOptions::new().read(true).write(true).open(&pipe) {
            Ok(f) => return Ok(f),
            Err(e) if e.raw_os_error() == Some(231) && Instant::now() < deadline => {
                // ERROR_PIPE_BUSY: wait for the next CreateNamedPipeW instance
                unsafe {
                    let _ = WaitNamedPipeW(PCWSTR(wide.as_ptr()), 200);
                }
            }
            Err(e) => return Err(e),
        }
    }
}

pub fn is_daemon_running(pipe_name: &str) -> bool {
    send_request_existing(pipe_name, &Request::Ping)
        .map(|r| r.ok)
        .unwrap_or(false)
}

fn spawn_detached_daemon(pipe: &str, idle_secs: u64) -> Result<()> {
    let exe = std::env::current_exe()?;
    let cmdline = format!(
        "\"{}\" daemon run --pipe \"{}\" --idle-secs {}",
        exe.display(),
        pipe,
        idle_secs
    );
    let mut wide = to_wide_null(&cmdline);
    let si = STARTUPINFOW {
        cb: std::mem::size_of::<STARTUPINFOW>() as u32,
        ..Default::default()
    };
    let mut pi = PROCESS_INFORMATION::default();

    unsafe {
        CreateProcessW(
            None,
            PWSTR(wide.as_mut_ptr()),
            None,
            None,
            false, // bInheritHandles = FALSE: never leak caller's stdout/stderr pipes
            PROCESS_CREATION_FLAGS(CREATE_NO_WINDOW | DETACHED_PROCESS),
            None,
            None,
            &si,
            &mut pi,
        )?;
        let _ = CloseHandle(pi.hThread);
        let _ = CloseHandle(pi.hProcess);
    }
    Ok(())
}

pub fn connect_or_spawn(pipe_name: &str, idle_secs: u64) -> Result<std::fs::File> {
    let pipe = normalize_pipe_name(pipe_name);
    if let Ok(f) = connect_pipe(&pipe) {
        return Ok(f);
    }

    spawn_detached_daemon(&pipe, idle_secs)?;

    let deadline = Instant::now() + Duration::from_millis(3000);
    while Instant::now() < deadline {
        if let Ok(f) = connect_pipe(&pipe) {
            return Ok(f);
        }
        thread::sleep(Duration::from_millis(20));
    }
    Err(WinCtlError::ipc(format!(
        "timed out waiting for daemon on {pipe}"
    )))
}

pub fn send_request_existing(pipe_name: &str, req: &Request) -> Result<Response> {
    let mut file = connect_pipe(pipe_name)
        .map_err(|e| WinCtlError::ipc(format!("cannot connect to {pipe_name}: {e}")))?;
    send_over_file(&mut file, req)
}

fn send_over_file(file: &mut std::fs::File, req: &Request) -> Result<Response> {
    write_json_line(file, req)?;
    let mut reader = BufReader::new(file);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    serde_json::from_str(line.trim())
        .map_err(|e| WinCtlError::ipc(format!("invalid daemon response: {e}")))
}

pub fn send_request(pipe_name: &str, req: &Request, idle_secs: u64) -> Result<Response> {
    let mut file = connect_or_spawn(pipe_name, idle_secs)?;
    send_over_file(&mut file, req)
}

pub fn stream_watch<F>(pipe_name: &str, opts: WatchOptions, idle_secs: u64, mut on_event: F) -> Result<()>
where
    F: FnMut(DesktopEvent),
{
    let mut file = connect_or_spawn(pipe_name, idle_secs)?;
    write_json_line(&mut file, &Request::Watch { opts })?;
    let reader = BufReader::new(file);
    for line in reader.lines() {
        let Ok(l) = line else { break };
        if l.trim().is_empty() {
            continue;
        }
        if let Ok(ev) = serde_json::from_str::<DesktopEvent>(&l) {
            on_event(ev);
        } else if let Ok(resp) = serde_json::from_str::<Response>(&l) {
            if let Some(err) = resp.error {
                return Err(WinCtlError::new(err.code, err.message));
            }
        }
    }
    Ok(())
}
