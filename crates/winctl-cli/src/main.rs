mod daemon;
mod format;

use std::io::{self, Read};
use std::process::ExitCode;

use clap::{Args, Parser, Subcommand, ValueEnum};

use winctl_core::engine::Engine;
use winctl_core::error::{ErrorCode, WinCtlError};
use winctl_core::logging::{init_tracing, read_tail};
use winctl_core::protocol::{
    ActionResult, BatchResult, CdpTarget, DaemonStatus, EventKind, InputMode, MouseButton, Request,
    Response, ShotResult, Snapshot, WaitResult, WatchOptions, WindowInfo, WindowTarget,
};
use winctl_core::win32::parse_hwnd;

#[derive(Parser)]
#[command(name = "winctl", version, about = "Native Windows UI Automation, CDP, and event-stream CLI")]
struct Cli {
    #[arg(long, global = true, help = "Output structured JSON")]
    json: bool,

    #[arg(long, global = true, help = "Run directly in-process without the background daemon")]
    no_daemon: bool,

    #[arg(long, global = true, env = "WINCTL_PIPE", help = "Named pipe override")]
    pipe: Option<String>,

    #[arg(long, global = true, default_value_t = 300, help = "Daemon idle timeout seconds")]
    idle_secs: u64,

    #[arg(short, long, global = true, help = "Verbose stderr tracing")]
    verbose: bool,

    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Args, Clone, Default)]
struct TargetArgs {
    #[arg(long, help = "Target HWND (hex 0x... or decimal)")]
    hwnd: Option<String>,
    #[arg(long, help = "Target window title substring")]
    title: Option<String>,
    #[arg(long, help = "Target process ID")]
    pid: Option<u32>,
    #[arg(long, help = "Target executable name (e.g. brave.exe)")]
    exe: Option<String>,
    #[arg(long, help = "Direct CDP port or ws:// URL (bypasses UIA for Chromium/Electron)")]
    cdp: Option<String>,
}

impl TargetArgs {
    fn to_target(&self) -> Result<WindowTarget, WinCtlError> {
        let hwnd = match &self.hwnd {
            Some(s) => Some(parse_hwnd(s)?),
            None => None,
        };
        Ok(WindowTarget {
            hwnd,
            title: self.title.clone(),
            pid: self.pid,
            exe: self.exe.clone(),
            cdp: self.cdp.clone(),
        })
    }
}

#[derive(Clone, Copy, ValueEnum)]
enum CliMode {
    Auto,
    Uia,
    Background,
    Foreground,
    Cdp,
}

impl From<CliMode> for InputMode {
    fn from(m: CliMode) -> Self {
        match m {
            CliMode::Auto => InputMode::Auto,
            CliMode::Uia => InputMode::Uia,
            CliMode::Background => InputMode::Background,
            CliMode::Foreground => InputMode::Foreground,
            CliMode::Cdp => InputMode::Cdp,
        }
    }
}

#[derive(Clone, Copy, ValueEnum)]
enum CliButton {
    Left,
    Right,
    Middle,
}

impl From<CliButton> for MouseButton {
    fn from(b: CliButton) -> Self {
        match b {
            CliButton::Left => MouseButton::Left,
            CliButton::Right => MouseButton::Right,
            CliButton::Middle => MouseButton::Middle,
        }
    }
}

#[derive(Subcommand)]
enum Cmd {
    /// List top-level windows with framework detection
    Windows {
        #[arg(long)]
        all: bool,
    },
    /// Discover local Chromium/Electron CDP debug targets
    CdpTargets {
        #[arg(long, value_delimiter = ',')]
        ports: Vec<u16>,
    },
    /// Focus a window
    Focus {
        #[command(flatten)]
        target: TargetArgs,
    },
    /// Send WM_CLOSE to a window
    Close {
        #[command(flatten)]
        target: TargetArgs,
    },
    /// Launch a program and wait briefly for its window
    Launch {
        program: String,
        #[arg(trailing_var_arg = true)]
        args: Vec<String>,
        #[arg(long, default_value_t = 2000)]
        wait_ms: u64,
    },
    /// Capture bulk-cached UIA or CDP accessibility tree with short refs
    Snapshot {
        #[command(flatten)]
        target: TargetArgs,
        #[arg(long, help = "Include non-interactive elements")]
        all: bool,
        #[arg(long, default_value_t = 12)]
        depth: u32,
        #[arg(long, default_value_t = 300)]
        max_nodes: usize,
        #[arg(long, help = "Emit diff against previous snapshot of same window")]
        diff: bool,
    },
    /// Click an element ref or screen coordinates
    Click {
        ref_id: Option<String>,
        #[arg(long)]
        x: Option<i32>,
        #[arg(long)]
        y: Option<i32>,
        #[command(flatten)]
        target: TargetArgs,
        #[arg(long, value_enum, default_value_t = CliMode::Auto)]
        mode: CliMode,
        #[arg(long, value_enum, default_value_t = CliButton::Left)]
        button: CliButton,
        #[arg(long)]
        double: bool,
        #[arg(long)]
        focus: bool,
        #[arg(long)]
        force: bool,
    },
    /// Type text into an element ref or focused window
    Type {
        #[arg(help = "Element ref (e.g. e3) or omit when using --target")]
        ref_id: Option<String>,
        #[arg(long, short = 't', help = "Text to type")]
        text: String,
        #[command(flatten)]
        target: TargetArgs,
        #[arg(long, value_enum, default_value_t = CliMode::Auto)]
        mode: CliMode,
        #[arg(long)]
        clear: bool,
        #[arg(long)]
        enter: bool,
        #[arg(long)]
        focus: bool,
        #[arg(long)]
        force: bool,
    },
    /// Send a key chord (e.g. ctrl+s, alt+f4, enter)
    Key {
        chord: String,
        #[command(flatten)]
        target: TargetArgs,
        #[arg(long)]
        focus: bool,
        #[arg(long)]
        force: bool,
    },
    /// Scroll a ref or coordinates (positive dy = up, negative = down)
    Scroll {
        ref_id: Option<String>,
        #[arg(long, allow_hyphen_values = true)]
        dy: i32,
        #[arg(long)]
        x: Option<i32>,
        #[arg(long)]
        y: Option<i32>,
        #[command(flatten)]
        target: TargetArgs,
        #[arg(long, value_enum, default_value_t = CliMode::Auto)]
        mode: CliMode,
        #[arg(long)]
        focus: bool,
        #[arg(long)]
        force: bool,
    },
    /// Drag between screen coordinates
    Drag {
        from_x: i32,
        from_y: i32,
        to_x: i32,
        to_y: i32,
        #[arg(long, default_value_t = 200)]
        duration_ms: u64,
        #[command(flatten)]
        target: TargetArgs,
        #[arg(long)]
        focus: bool,
        #[arg(long)]
        force: bool,
    },
    /// Navigate a CDP browser/Electron target
    Navigate {
        url: String,
        #[arg(long)]
        cdp: String,
    },
    /// Evaluate JavaScript in a CDP target
    Eval {
        expr: String,
        #[arg(long)]
        cdp: String,
    },
    /// Background window capture or full desktop screenshot with optional Set-of-Mark
    Shot {
        #[arg(short, long, default_value = "shot.png")]
        out: String,
        #[command(flatten)]
        target: TargetArgs,
        #[arg(long)]
        screen: bool,
        #[arg(long, default_value_t = 1920)]
        max_dim: u32,
        #[arg(long, help = "Draw Set-of-Mark element boxes and ref badges")]
        som: bool,
    },
    /// Event-driven wait for title, text, element removal, or fixed delay
    Wait {
        #[command(flatten)]
        target: TargetArgs,
        #[arg(long)]
        text: Option<String>,
        #[arg(long)]
        gone: Option<String>,
        #[arg(long)]
        wait_title: Option<String>,
        #[arg(long)]
        ms: Option<u64>,
        #[arg(long, default_value_t = 5000)]
        timeout_ms: u64,
    },
    /// Stream real-time WinEvent, frame-delta, and CDP events as NDJSON
    Watch {
        #[command(flatten)]
        target: TargetArgs,
        #[arg(long, value_delimiter = ',', help = "Comma-separated event kinds")]
        events: Vec<String>,
        #[arg(long, default_value_t = 25)]
        debounce_ms: u64,
        #[arg(long, default_value_t = 0, help = "Visual delta capture interval ms (0=off)")]
        frame_ms: u64,
        #[arg(long)]
        max_events: Option<u64>,
        #[arg(long)]
        duration_ms: Option<u64>,
    },
    /// Execute a JSON array or JSONL batch of requests in one round-trip
    Batch {
        #[arg(short, long, help = "JSON file (reads stdin if omitted)")]
        file: Option<String>,
        #[arg(long)]
        continue_on_error: bool,
    },
    /// Manage the background named-pipe daemon
    Daemon {
        #[command(subcommand)]
        action: DaemonCmd,
    },
    /// Check system health, DPI, UIA, WinEvent hook, CDP, and logs
    Doctor,
    /// Inspect structured JSONL audit logs
    Logs {
        #[arg(long, default_value_t = 30)]
        tail: usize,
        #[arg(long)]
        level: Option<String>,
    },
}

#[derive(Subcommand)]
enum DaemonCmd {
    Run,
    Start,
    Status,
    Stop,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    init_tracing(cli.verbose);

    let pipe = cli
        .pipe
        .as_deref()
        .map(daemon::normalize_pipe_name)
        .unwrap_or_else(daemon::default_pipe_name);

    match run(cli, &pipe) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            if std::env::args().any(|a| a == "--json") {
                let payload = Response::err(e.code, e.message);
                println!("{}", serde_json::to_string(&payload).unwrap_or_default());
            } else {
                eprintln!("error [{:?}]: {}", e.code, e.message);
            }
            ExitCode::FAILURE
        }
    }
}

fn exec_req(cli: &Cli, pipe: &str, req: Request) -> Result<Response, WinCtlError> {
    if cli.no_daemon {
        let eng = Engine::new("cli")?;
        Ok(eng.execute(req))
    } else {
        daemon::send_request(pipe, &req, cli.idle_secs)
    }
}

fn unwrap_data<T: serde::de::DeserializeOwned>(resp: Response) -> Result<T, WinCtlError> {
    if !resp.ok {
        let err = resp.error.unwrap_or(winctl_core::protocol::ErrorPayload {
            code: ErrorCode::Internal,
            message: "unknown error".to_string(),
        });
        return Err(WinCtlError::new(err.code, err.message));
    }
    let val = resp.data.unwrap_or(serde_json::Value::Null);
    serde_json::from_value(val)
        .map_err(|e| WinCtlError::new(ErrorCode::Internal, format!("response decode error: {e}")))
}

fn print_val<T: serde::Serialize>(json_mode: bool, val: &T, human: impl FnOnce(&T) -> String) {
    if json_mode {
        println!("{}", serde_json::to_string(val).unwrap_or_default());
    } else {
        print!("{}", human(val));
        if !human_ends_newline(val) {
            println!();
        }
    }
}

fn human_ends_newline<T>(_v: &T) -> bool {
    false
}

fn run(cli: Cli, pipe: &str) -> Result<(), WinCtlError> {
    match &cli.cmd {
        Cmd::Daemon { action } => match action {
            DaemonCmd::Run => daemon::run_daemon(pipe, cli.idle_secs),
            DaemonCmd::Start => {
                daemon::ensure_daemon(pipe, cli.idle_secs)?;
                let st: DaemonStatus =
                    unwrap_data(daemon::send_request_existing(pipe, &Request::Status)?)?;
                if cli.json {
                    println!("{}", serde_json::to_string(&st).unwrap());
                } else {
                    println!("{}", format::format_daemon_status(&st));
                }
                Ok(())
            }
            DaemonCmd::Status => {
                match daemon::send_request_existing(pipe, &Request::Status) {
                    Ok(resp) => {
                        let st: DaemonStatus = unwrap_data(resp)?;
                        if cli.json {
                            println!("{}", serde_json::to_string(&st).unwrap());
                        } else {
                            println!("{}", format::format_daemon_status(&st));
                        }
                    }
                    Err(_) => {
                        let st = DaemonStatus {
                            running: false,
                            pid: 0,
                            pipe: pipe.to_string(),
                            uptime_secs: 0,
                            requests_served: 0,
                            cached_snapshots: 0,
                            cached_refs: 0,
                            active_streams: 0,
                        };
                        if cli.json {
                            println!("{}", serde_json::to_string(&st).unwrap());
                        } else {
                            println!("{}", format::format_daemon_status(&st));
                        }
                    }
                }
                Ok(())
            }
            DaemonCmd::Stop => {
                let resp = daemon::send_request_existing(pipe, &Request::Shutdown)?;
                if cli.json {
                    println!("{}", serde_json::to_string(&resp).unwrap());
                } else {
                    println!("daemon stopped");
                }
                Ok(())
            }
        },
        Cmd::Doctor => {
            let eng = Engine::new("doctor")?;
            let running = daemon::is_daemon_running(pipe);
            let rep = eng.doctor(running);
            if cli.json {
                println!("{}", serde_json::to_string(&rep).unwrap());
            } else {
                println!("{}", format::format_doctor(&rep));
            }
            Ok(())
        }
        Cmd::Logs { tail, level } => {
            let records = read_tail(*tail, level.as_deref())?;
            if cli.json {
                println!("{}", serde_json::to_string(&records).unwrap());
            } else {
                print!("{}", format::format_logs(&records));
            }
            Ok(())
        }
        Cmd::Windows { all } => {
            let wins: Vec<WindowInfo> = unwrap_data(exec_req(&cli, pipe, Request::Windows { all: *all })?)?;
            if cli.json {
                println!("{}", serde_json::to_string(&wins).unwrap());
            } else {
                print!("{}", format::format_windows(&wins));
            }
            Ok(())
        }
        Cmd::CdpTargets { ports } => {
            let targets: Vec<CdpTarget> = unwrap_data(exec_req(
                &cli,
                pipe,
                Request::CdpTargets {
                    ports: ports.clone(),
                },
            )?)?;
            if cli.json {
                println!("{}", serde_json::to_string(&targets).unwrap());
            } else {
                print!("{}", format::format_cdp_targets(&targets));
            }
            Ok(())
        }
        Cmd::Focus { target } => {
            let win: WindowInfo = unwrap_data(exec_req(
                &cli,
                pipe,
                Request::Focus {
                    target: target.to_target()?,
                },
            )?)?;
            if cli.json {
                println!("{}", serde_json::to_string(&win).unwrap());
            } else {
                println!("focused {} \"{}\"", win.hwnd_hex, win.title);
            }
            Ok(())
        }
        Cmd::Close { target } => {
            let win: WindowInfo = unwrap_data(exec_req(
                &cli,
                pipe,
                Request::Close {
                    target: target.to_target()?,
                },
            )?)?;
            if cli.json {
                println!("{}", serde_json::to_string(&win).unwrap());
            } else {
                println!("closed {} \"{}\"", win.hwnd_hex, win.title);
            }
            Ok(())
        }
        Cmd::Launch {
            program,
            args,
            wait_ms,
        } => {
            let win: WindowInfo = unwrap_data(exec_req(
                &cli,
                pipe,
                Request::Launch {
                    program: program.clone(),
                    args: args.clone(),
                    wait_ms: *wait_ms,
                },
            )?)?;
            if cli.json {
                println!("{}", serde_json::to_string(&win).unwrap());
            } else {
                println!("launched pid={} {} \"{}\"", win.pid, win.hwnd_hex, win.title);
            }
            Ok(())
        }
        Cmd::Snapshot {
            target,
            all,
            depth,
            max_nodes,
            diff,
        } => {
            let snap: Snapshot = unwrap_data(exec_req(
                &cli,
                pipe,
                Request::Snapshot {
                    target: target.to_target()?,
                    interactive: !*all,
                    max_depth: *depth,
                    max_nodes: *max_nodes,
                    diff: *diff,
                },
            )?)?;
            if cli.json {
                println!("{}", serde_json::to_string(&snap).unwrap());
            } else {
                print!("{}", format::format_snapshot(&snap));
            }
            Ok(())
        }
        Cmd::Click {
            ref_id,
            x,
            y,
            target,
            mode,
            button,
            double,
            focus,
            force,
        } => {
            let res: ActionResult = unwrap_data(exec_req(
                &cli,
                pipe,
                Request::Click {
                    ref_id: ref_id.clone(),
                    x: *x,
                    y: *y,
                    target: target.to_target()?,
                    mode: (*mode).into(),
                    button: (*button).into(),
                    double: *double,
                    focus: *focus,
                    force: *force,
                },
            )?)?;
            print_val(cli.json, &res, format::format_action);
            Ok(())
        }
        Cmd::Type {
            ref_id,
            text,
            target,
            mode,
            clear,
            enter,
            focus,
            force,
        } => {
            let res: ActionResult = unwrap_data(exec_req(
                &cli,
                pipe,
                Request::Type {
                    ref_id: ref_id.clone(),
                    text: text.clone(),
                    target: target.to_target()?,
                    mode: (*mode).into(),
                    clear: *clear,
                    enter: *enter,
                    focus: *focus,
                    force: *force,
                },
            )?)?;
            print_val(cli.json, &res, format::format_action);
            Ok(())
        }
        Cmd::Key {
            chord,
            target,
            focus,
            force,
        } => {
            let res: ActionResult = unwrap_data(exec_req(
                &cli,
                pipe,
                Request::Key {
                    chord: chord.clone(),
                    target: target.to_target()?,
                    focus: *focus,
                    force: *force,
                },
            )?)?;
            print_val(cli.json, &res, format::format_action);
            Ok(())
        }
        Cmd::Scroll {
            ref_id,
            dy,
            x,
            y,
            target,
            mode,
            focus,
            force,
        } => {
            let res: ActionResult = unwrap_data(exec_req(
                &cli,
                pipe,
                Request::Scroll {
                    ref_id: ref_id.clone(),
                    x: *x,
                    y: *y,
                    dy: *dy,
                    target: target.to_target()?,
                    mode: (*mode).into(),
                    focus: *focus,
                    force: *force,
                },
            )?)?;
            print_val(cli.json, &res, format::format_action);
            Ok(())
        }
        Cmd::Drag {
            from_x,
            from_y,
            to_x,
            to_y,
            duration_ms,
            target,
            focus,
            force,
        } => {
            let res: ActionResult = unwrap_data(exec_req(
                &cli,
                pipe,
                Request::Drag {
                    from_x: *from_x,
                    from_y: *from_y,
                    to_x: *to_x,
                    to_y: *to_y,
                    duration_ms: *duration_ms,
                    target: target.to_target()?,
                    focus: *focus,
                    force: *force,
                },
            )?)?;
            print_val(cli.json, &res, format::format_action);
            Ok(())
        }
        Cmd::Navigate { url, cdp } => {
            let val: serde_json::Value = unwrap_data(exec_req(
                &cli,
                pipe,
                Request::Navigate {
                    url: url.clone(),
                    cdp: cdp.clone(),
                },
            )?)?;
            println!("{}", serde_json::to_string(&val).unwrap());
            Ok(())
        }
        Cmd::Eval { expr, cdp } => {
            let val: serde_json::Value = unwrap_data(exec_req(
                &cli,
                pipe,
                Request::Eval {
                    expr: expr.clone(),
                    cdp: cdp.clone(),
                },
            )?)?;
            println!("{}", serde_json::to_string(&val).unwrap());
            Ok(())
        }
        Cmd::Shot {
            out,
            target,
            screen,
            max_dim,
            som,
        } => {
            let res: ShotResult = unwrap_data(exec_req(
                &cli,
                pipe,
                Request::Shot {
                    target: target.to_target()?,
                    out: out.clone(),
                    screen: *screen,
                    max_dim: *max_dim,
                    som: *som,
                },
            )?)?;
            print_val(cli.json, &res, format::format_shot);
            Ok(())
        }
        Cmd::Wait {
            target,
            text,
            gone,
            wait_title,
            ms,
            timeout_ms,
        } => {
            let res: WaitResult = unwrap_data(exec_req(
                &cli,
                pipe,
                Request::Wait {
                    target: target.to_target()?,
                    text: text.clone(),
                    gone: gone.clone(),
                    title: wait_title.clone(),
                    ms: *ms,
                    timeout_ms: *timeout_ms,
                },
            )?)?;
            print_val(cli.json, &res, format::format_wait);
            Ok(())
        }
        Cmd::Watch {
            target,
            events,
            debounce_ms,
            frame_ms,
            max_events,
            duration_ms,
        } => {
            let mut mask = 0u32;
            for name in events {
                let kind = EventKind::parse_name(name)
                    .ok_or_else(|| WinCtlError::invalid(format!("unknown event kind '{name}'")))?;
                mask |= kind.mask_bit();
            }
            let opts = WatchOptions {
                target: target.to_target()?,
                event_mask: mask,
                debounce_ms: *debounce_ms,
                frame_ms: *frame_ms,
                max_events: *max_events,
                duration_ms: *duration_ms,
            };

            let json_mode = cli.json;
            if cli.no_daemon {
                let eng = Engine::new("watch")?;
                let (tx, rx) = std::sync::mpsc::channel();
                let max_ev = opts.max_events;
                let deadline = opts
                    .duration_ms
                    .map(|ms| std::time::Instant::now() + std::time::Duration::from_millis(ms));
                let stream = eng.start_watch(opts, move |ev| {
                    let _ = tx.send(ev);
                })?;
                let mut count = 0u64;
                loop {
                    if let Some(dl) = deadline {
                        if std::time::Instant::now() >= dl {
                            break;
                        }
                    }
                    let slice = deadline
                        .map(|dl| {
                            dl.saturating_duration_since(std::time::Instant::now())
                                .min(std::time::Duration::from_millis(100))
                        })
                        .unwrap_or_else(|| std::time::Duration::from_millis(100));
                    match rx.recv_timeout(slice) {
                        Ok(ev) => {
                            if json_mode {
                                println!("{}", serde_json::to_string(&ev).unwrap());
                            } else {
                                println!("{}", format::format_event_compact(&ev));
                            }
                            count += 1;
                            if let Some(m) = max_ev {
                                if count >= m {
                                    break;
                                }
                            }
                        }
                        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                }
                stream.stop();
                Ok(())
            } else {
                daemon::stream_watch(pipe, opts, cli.idle_secs, move |ev| {
                    if json_mode {
                        println!("{}", serde_json::to_string(&ev).unwrap());
                    } else {
                        println!("{}", format::format_event_compact(&ev));
                    }
                })
            }
        }
        Cmd::Batch {
            file,
            continue_on_error,
        } => {
            let raw = match file {
                Some(path) => std::fs::read_to_string(path)?,
                None => {
                    let mut buf = String::new();
                    io::stdin().read_to_string(&mut buf)?;
                    buf
                }
            };
            let steps = parse_batch_input(&raw)?;
            let res: BatchResult = unwrap_data(exec_req(
                &cli,
                pipe,
                Request::Batch {
                    steps,
                    continue_on_error: *continue_on_error,
                },
            )?)?;
            if cli.json {
                println!("{}", serde_json::to_string(&res).unwrap());
            } else {
                print!("{}", format::format_batch(&res));
            }
            if res.ok {
                Ok(())
            } else {
                Err(WinCtlError::new(
                    ErrorCode::Internal,
                    "one or more batch steps failed",
                ))
            }
        }
    }
}

fn parse_batch_input(raw: &str) -> Result<Vec<Request>, WinCtlError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    if trimmed.starts_with('[') {
        return serde_json::from_str(trimmed)
            .map_err(|e| WinCtlError::invalid(format!("invalid batch JSON array: {e}")));
    }
    let mut steps = Vec::new();
    for (idx, line) in trimmed.lines().enumerate() {
        let l = line.trim();
        if l.is_empty() {
            continue;
        }
        let step: Request = serde_json::from_str(l)
            .map_err(|e| WinCtlError::invalid(format!("invalid JSONL on line {}: {e}", idx + 1)))?;
        steps.push(step);
    }
    Ok(steps)
}
