mod daemon;
mod format;

use std::collections::BTreeMap;
use std::io::{self, Read};
use std::os::windows::ffi::OsStrExt;
use std::process::ExitCode;

use clap::{Args, Parser, Subcommand, ValueEnum};
use windows::core::PCWSTR;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

use winctl_core::auth::{AuthStatus, EnrollResult, UnlockResult};
use winctl_core::engine::Engine;
use winctl_core::error::{ErrorCode, WinCtlError};
use winctl_core::hardware::{
    AudioEndpoint, BrightnessSetResult, DisplayInfo, NetAdapter, VcpValue, WifiInterface,
    WifiNetwork,
};
use winctl_core::logging::{init_tracing, read_tail};
use winctl_core::model3d::run_model3d_indicator;
use winctl_core::overlay::{
    HotkeyHandle, HudResult, PickResult, PromptResult, SketchResult, SnipResult, parse_hotkey_spec,
    run_indicator, run_indicator_with_tray,
};
use winctl_core::policy::{PolicyConfig, PolicyPatch};
use winctl_core::protocol::{
    ActionResult, BatchResult, CdpTarget, DaemonStatus, EventKind, InputMode, MouseButton, Request,
    Response, ShotResult, Snapshot, WaitResult, WatchOptions, WindowInfo, WindowTarget,
};
use winctl_core::registry::{
    EntryKind, ImportResult, RegistryDocument, RegistryEntry, ToolRunResult,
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
    /// Maximize, minimize, or restore a window natively
    State {
        #[arg(help = "maximize, minimize, or restore")]
        state: String,
        #[command(flatten)]
        target: TargetArgs,
    },
    /// Move and/or resize a window natively via SetWindowPos
    Resize {
        #[command(flatten)]
        target: TargetArgs,
        #[arg(long, allow_hyphen_values = true)]
        x: Option<i32>,
        #[arg(long, allow_hyphen_values = true)]
        y: Option<i32>,
        #[arg(long)]
        w: Option<i32>,
        #[arg(long)]
        h: Option<i32>,
    },
    /// Open a file, folder, or ms-settings URI with its registered native Windows app
    Open {
        target: String,
    },
    /// Launch a program and wait briefly for its window (enforced by binary policy)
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
    /// Native sound card / WASAPI Core Audio control
    Audio {
        #[command(subcommand)]
        action: AudioCmd,
    },
    /// Native display brightness (DDC/CI, LCD IOCTL, GPU Gamma LUT) and VCP registers
    Display {
        #[command(subcommand)]
        action: DisplayCmd,
    },
    /// Native Wi-Fi WLAN firmware control
    Wifi {
        #[command(subcommand)]
        action: WifiCmd,
    },
    /// Native Ethernet / NIC inspection and SetupAPI enable/disable
    Net {
        #[command(subcommand)]
        action: NetCmd,
    },
    /// Register, store, run, import, and export services, proxies, tools, and CDP endpoints
    Registry {
        #[command(subcommand)]
        action: Box<RegistryCmd>,
    },
    /// Controller passkey (RFC 6238 TOTP, Windows DPAPI sealed) for elevation gating
    Auth {
        #[command(subcommand)]
        action: AuthCmd,
    },
    /// Verify passkey then run a winctl subcommand elevated via Windows UAC (runas)
    Elevate {
        #[arg(long, env = "WINCTL_PASSKEY", help = "6-digit TOTP code from authenticator")]
        code: String,
        #[arg(trailing_var_arg = true, required = true)]
        args: Vec<String>,
    },
    /// Inspect or modify hard runtime policy (passkey-gated when enrolled)
    Policy {
        #[command(subcommand)]
        action: PolicyCmd,
    },
    /// Native anywhere floating prompt bar (captures foreground context + optional registered handler)
    Prompt {
        #[arg(long, default_value = "winctl prompt")]
        header: String,
        #[arg(long, default_value = "")]
        initial: String,
        #[arg(long)]
        at_cursor: bool,
        #[arg(long, default_value_t = 0)]
        timeout_ms: u32,
        #[arg(long)]
        attachment: Option<String>,
        #[arg(long, help = "Registered registry.json entry name to receive prompt JSON on stdin")]
        handler: Option<String>,
        #[arg(long, help = "Show handler output in native brief-answer HUD")]
        hud: bool,
    },
    /// Native anywhere frozen-screen sketch overlay (ink, Shift=box, Alt=arrow, Tab=chain prompt)
    Sketch {
        #[arg(short, long, default_value = "sketch.png")]
        out: String,
        #[arg(long)]
        full_screen: bool,
        #[arg(long, default_value_t = 48)]
        padding: i32,
        #[arg(long, default_value_t = 0)]
        timeout_ms: u32,
        #[arg(long)]
        handler: Option<String>,
        #[arg(long)]
        hud: bool,
    },
    /// Native anywhere rubber-band screen region snip
    Snip {
        #[arg(short, long, default_value = "snip.png")]
        out: String,
        #[arg(long, default_value_t = 0)]
        timeout_ms: u32,
        #[arg(long, help = "Open anywhere prompt attached to the snipped image")]
        prompt: bool,
        #[arg(long)]
        handler: Option<String>,
        #[arg(long)]
        hud: bool,
    },
    /// Native anywhere pixel/color/coord/window eyedropper (auto-copies #RRGGBB)
    Pick {
        #[arg(long, help = "Do not copy hex color to clipboard")]
        no_copy: bool,
        #[arg(long, default_value_t = 0)]
        timeout_ms: u32,
    },
    /// Native topmost non-focus-stealing brief-answer HUD card
    Hud {
        #[arg(long, default_value = "winctl")]
        title: String,
        #[arg(short, long)]
        text: String,
        #[arg(long, default_value_t = 4500)]
        ttl_ms: u32,
        #[arg(long, allow_hyphen_values = true, default_value_t = -1)]
        x: i32,
        #[arg(long, allow_hyphen_values = true, default_value_t = -1)]
        y: i32,
    },
    /// Listen for global Windows hotkeys (RegisterHotKey) and trigger overlays or registered tools
    Hotkey {
        #[arg(
            long = "bind",
            required = true,
            help = "chord=action (e.g. alt+shift+space=prompt, alt+shift+s=sketch, alt+shift+x=snip, alt+shift+c=pick, or registered tool name)"
        )]
        binds: Vec<String>,
        #[arg(long, help = "Handler name from registry.json for prompt/sketch")]
        handler: Option<String>,
        #[arg(long, help = "Show brief-answer HUD for handler replies")]
        hud: bool,
        #[arg(long, default_value_t = 0, help = "Exit after N ms (0 = run until Ctrl+C)")]
        duration_ms: u64,
    },
    /// Show live animated transparent background indicator (mambo, crab, orb, code, or any 3D .fbx/.glb/.vrm via --model)
    Indicator {
        #[arg(long, default_value = "mambo", help = "mambo, crab, orb, or code")]
        style: String,
        #[arg(long, help = "Path to real 3D model (.fbx, .glb, .gltf, .vrm)")]
        model: Option<String>,
        #[arg(long, default_value_t = 240, help = "3D canvas width in px")]
        width: i32,
        #[arg(long, default_value_t = 320, help = "3D canvas height in px")]
        height: i32,
        #[arg(long, help = "Frame upper body / head close-up for 3D models")]
        bust: bool,
        #[arg(long, help = "Super-deformed Chibi 3D proportions")]
        chibi: bool,
        #[arg(long, default_value = "")]
        label: String,
        #[arg(long, allow_hyphen_values = true, default_value_t = -1)]
        x: i32,
        #[arg(long, allow_hyphen_values = true, default_value_t = -1)]
        y: i32,
        #[arg(long, default_value_t = 0, help = "Auto-close after N ms (0 = until right-clicked)")]
        duration_ms: u32,
    },
    /// Run live background mode: animated transparent indicator (or 3D --model) + system tray + global hotkeys
    Live {
        #[arg(long, default_value = "mambo", help = "Indicator style: mambo, crab, orb, or code")]
        style: String,
        #[arg(long, help = "Path to real 3D model (.fbx, .glb, .gltf, .vrm)")]
        model: Option<String>,
        #[arg(long, default_value_t = 240)]
        width: i32,
        #[arg(long, default_value_t = 320)]
        height: i32,
        #[arg(long, help = "Frame upper body / head close-up for 3D models")]
        bust: bool,
        #[arg(long, help = "Super-deformed Chibi 3D proportions")]
        chibi: bool,
        #[arg(long, default_value = "")]
        label: String,
        #[arg(long, help = "Registered handler from registry.json for prompt/sketch")]
        handler: Option<String>,
        #[arg(long, default_value_t = true, action = clap::ArgAction::Set, help = "Show brief-answer HUD for handler replies")]
        hud: bool,
    },
}

#[derive(Subcommand)]
enum PolicyCmd {
    /// Show active runtime policy
    Show,
    /// Update hard runtime policy flags or program blocklist
    Set {
        #[arg(long)]
        block_synthetic_web_ui: Option<bool>,
        #[arg(long)]
        enforce_native_media_open: Option<bool>,
        #[arg(long)]
        require_registered_launch: Option<bool>,
        #[arg(long)]
        deny_program: Option<String>,
        #[arg(long)]
        allow_program: Option<String>,
        #[arg(long, env = "WINCTL_PASSKEY")]
        passkey: Option<String>,
    },
    /// Reset policy to strict defaults
    Reset {
        #[arg(long, env = "WINCTL_PASSKEY")]
        passkey: Option<String>,
    },
    /// Export policy JSON to stdout or file
    Export {
        #[arg(short, long)]
        out: Option<String>,
    },
    /// Import policy JSON from file or stdin
    Import {
        #[arg(short, long)]
        file: Option<String>,
        #[arg(long, env = "WINCTL_PASSKEY")]
        passkey: Option<String>,
    },
}

#[derive(Subcommand)]
enum AudioCmd {
    /// List active audio endpoints (render and optional capture)
    List {
        #[arg(long)]
        capture: bool,
    },
    /// Set master volume (0..100) on default or matching endpoint
    Volume {
        level: u32,
        #[arg(long)]
        device: Option<String>,
        #[arg(long)]
        capture: bool,
    },
    /// Set mute state: on, off, or toggle
    Mute {
        mode: String,
        #[arg(long)]
        device: Option<String>,
        #[arg(long)]
        capture: bool,
    },
}

#[derive(Subcommand)]
enum DisplayCmd {
    /// List physical displays, DDC/CI, LCD IOCTL, and gamma status
    List,
    /// Set display brightness (0..100) via auto, ddcci, lcd, or gamma
    Brightness {
        level: u32,
        #[arg(long, default_value_t = 0)]
        index: u32,
        #[arg(long, default_value = "auto")]
        method: String,
    },
    /// Read a raw DDC/CI VCP register (hex 0x10 or decimal)
    VcpGet {
        code: String,
        #[arg(long, default_value_t = 0)]
        index: u32,
    },
    /// Write a raw DDC/CI VCP register (passkey-gated when enrolled)
    VcpSet {
        code: String,
        value: u32,
        #[arg(long, default_value_t = 0)]
        index: u32,
        #[arg(long, env = "WINCTL_PASSKEY")]
        passkey: Option<String>,
    },
}

#[derive(Subcommand)]
enum WifiCmd {
    /// Query native WLAN interface status, SSID, PHY, signal, and radio state
    Status,
    /// List visible Wi-Fi networks (--scan triggers hardware scan)
    Networks {
        #[arg(long)]
        scan: bool,
    },
    /// Connect to a saved Wi-Fi profile (passkey-gated when enrolled)
    Connect {
        profile: String,
        #[arg(long, env = "WINCTL_PASSKEY")]
        passkey: Option<String>,
    },
    /// Disconnect active Wi-Fi association (passkey-gated when enrolled)
    Disconnect {
        #[arg(long, env = "WINCTL_PASSKEY")]
        passkey: Option<String>,
    },
    /// Toggle Wi-Fi software radio state: on or off (passkey-gated)
    Radio {
        state: String,
        #[arg(long, env = "WINCTL_PASSKEY")]
        passkey: Option<String>,
    },
}

#[derive(Subcommand)]
enum NetCmd {
    /// List Ethernet, Wi-Fi, and virtual network adapters with counters
    List {
        #[arg(long)]
        loopback: bool,
    },
    /// Enable a network adapter via SetupAPI (requires elevation + passkey if enrolled)
    Enable {
        adapter: String,
        #[arg(long, env = "WINCTL_PASSKEY")]
        passkey: Option<String>,
    },
    /// Disable a network adapter via SetupAPI (requires elevation + passkey if enrolled)
    Disable {
        adapter: String,
        #[arg(long, env = "WINCTL_PASSKEY")]
        passkey: Option<String>,
    },
}

#[derive(Subcommand)]
enum RegistryCmd {
    /// Register or update a service, proxy, tool, or CDP endpoint
    Add {
        #[arg(long)]
        name: String,
        #[arg(long, help = "service, proxy, tool, or cdp")]
        kind: String,
        #[arg(long)]
        command: Option<String>,
        #[arg(long, value_delimiter = ',')]
        args: Vec<String>,
        #[arg(long)]
        cwd: Option<String>,
        #[arg(long)]
        url: Option<String>,
        #[arg(long)]
        cdp_port: Option<u16>,
        #[arg(long)]
        proxy: Option<String>,
        #[arg(long, value_delimiter = ',')]
        no_proxy: Vec<String>,
        #[arg(long = "env", help = "KEY=VALUE pairs (repeatable)")]
        env_pairs: Vec<String>,
        #[arg(long, value_delimiter = ',')]
        tags: Vec<String>,
        #[arg(long)]
        requires_elevation: bool,
        #[arg(long)]
        disabled: bool,
        #[arg(long)]
        description: Option<String>,
    },
    /// List registered entries
    List {
        #[arg(long)]
        kind: Option<String>,
        #[arg(long)]
        tag: Option<String>,
    },
    /// Inspect one registered entry
    Get { name: String },
    /// Remove a registered entry
    Rm { name: String },
    /// Set or clear default proxy name
    DefaultProxy { name: Option<String> },
    /// Show active dynamic prompt handler and failover chain
    HandlerStatus,
    /// Switch active prompt handler dynamically (registered name, 'auto', or 'none')
    HandlerSet { name: Option<String> },
    /// Set ordered prompt handler failover chain (comma-separated or positional; empty to clear)
    HandlerFallback {
        #[arg(value_delimiter = ',')]
        chain: Vec<String>,
    },
    /// Export registry to stdout or file (secrets redacted by default)
    Export {
        #[arg(short, long)]
        out: Option<String>,
        #[arg(long)]
        include_secrets: bool,
    },
    /// Import registry JSON from file or stdin
    Import {
        #[arg(short, long)]
        file: Option<String>,
        #[arg(long, help = "Replace entire registry instead of merging")]
        replace: bool,
    },
    /// Execute a registered tool/service with its stored env and proxy
    Run {
        name: String,
        #[arg(long, env = "WINCTL_PASSKEY")]
        passkey: Option<String>,
        #[arg(trailing_var_arg = true)]
        args: Vec<String>,
    },
}

#[derive(Subcommand)]
enum AuthCmd {
    /// Show passkey enrollment and elevation lease status
    Status,
    /// Generate (or import via --secret) a TOTP passkey sealed with DPAPI for any authenticator
    Enroll {
        #[arg(long, default_value = "winctl")]
        issuer: String,
        #[arg(long, default_value = "controller")]
        account: String,
        #[arg(long, help = "Optional existing Base32 secret from third-party authenticator")]
        secret: Option<String>,
        #[arg(long)]
        force: bool,
    },
    /// Verify a 6-digit TOTP code from your authenticator
    Verify {
        #[arg(long)]
        code: String,
    },
    /// Unlock a time-bounded elevation lease in daemon memory
    Unlock {
        #[arg(long)]
        code: String,
        #[arg(long, default_value_t = 300)]
        ttl_secs: u64,
    },
    /// Immediately revoke active elevation lease
    Lock,
    /// Remove enrolled passkey
    Revoke {
        #[arg(long)]
        code: Option<String>,
        #[arg(long)]
        force: bool,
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
                let st: DaemonStatus =
                    unwrap_data(daemon::send_request(pipe, &Request::Status, cli.idle_secs)?)?;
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
        Cmd::State { state, target } => {
            let win: WindowInfo = unwrap_data(exec_req(
                &cli,
                pipe,
                Request::WindowState {
                    target: target.to_target()?,
                    state: state.clone(),
                },
            )?)?;
            if cli.json {
                println!("{}", serde_json::to_string(&win).unwrap());
            } else {
                println!(
                    "{} {} \"{}\" [{},{} {}x{}]",
                    state, win.hwnd_hex, win.title, win.rect.x, win.rect.y, win.rect.w, win.rect.h
                );
            }
            Ok(())
        }
        Cmd::Resize { target, x, y, w, h } => {
            let win: WindowInfo = unwrap_data(exec_req(
                &cli,
                pipe,
                Request::WindowBounds {
                    target: target.to_target()?,
                    x: *x,
                    y: *y,
                    w: *w,
                    h: *h,
                },
            )?)?;
            if cli.json {
                println!("{}", serde_json::to_string(&win).unwrap());
            } else {
                println!(
                    "bounds {} \"{}\" [{},{} {}x{}]",
                    win.hwnd_hex, win.title, win.rect.x, win.rect.y, win.rect.w, win.rect.h
                );
            }
            Ok(())
        }
        Cmd::Open { target } => {
            let val: serde_json::Value = unwrap_data(exec_req(
                &cli,
                pipe,
                Request::Open {
                    target: target.clone(),
                },
            )?)?;
            if cli.json {
                println!("{}", serde_json::to_string(&val).unwrap());
            } else {
                println!("opened natively: {target}");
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
        Cmd::Audio { action } => handle_audio(&cli, pipe, action),
        Cmd::Display { action } => handle_display(&cli, pipe, action),
        Cmd::Wifi { action } => handle_wifi(&cli, pipe, action),
        Cmd::Net { action } => handle_net(&cli, pipe, action),
        Cmd::Registry { action } => handle_registry(&cli, pipe, action),
        Cmd::Auth { action } => handle_auth(&cli, pipe, action),
        Cmd::Elevate { code, args } => handle_elevate(&cli, pipe, code, args),
        Cmd::Policy { action } => handle_policy(&cli, pipe, action),
        Cmd::Prompt {
            header,
            initial,
            at_cursor,
            timeout_ms,
            attachment,
            handler,
            hud,
        } => {
            let res: PromptResult = unwrap_data(exec_req(
                &cli,
                pipe,
                Request::Prompt {
                    header: header.clone(),
                    initial: initial.clone(),
                    at_cursor: *at_cursor,
                    timeout_ms: *timeout_ms,
                    attachment: attachment.clone(),
                    handler: handler.clone(),
                    hud: *hud,
                },
            )?)?;
            if cli.json {
                println!("{}", serde_json::to_string(&res).unwrap());
            } else if res.submitted {
                println!("prompt: \"{}\" (ctx={} \"{}\")", res.text, res.prev_exe, res.prev_title);
                if let Some(ref out) = res.handler_output {
                    println!("{out}");
                }
            } else {
                println!("prompt cancelled");
            }
            Ok(())
        }
        Cmd::Sketch {
            out,
            full_screen,
            padding,
            timeout_ms,
            handler,
            hud,
        } => {
            let res: SketchResult = unwrap_data(exec_req(
                &cli,
                pipe,
                Request::Sketch {
                    out: out.clone(),
                    full_screen: *full_screen,
                    padding: *padding,
                    timeout_ms: *timeout_ms,
                    handler: handler.clone(),
                    hud: *hud,
                },
            )?)?;
            if cli.json {
                println!("{}", serde_json::to_string(&res).unwrap());
            } else if res.committed {
                println!(
                    "sketch saved {} ({}x{}, {} strokes)",
                    res.path, res.width, res.height, res.stroke_count
                );
                if let Some(ref p) = res.prompt {
                    if p.submitted {
                        println!("chained prompt: \"{}\"", p.text);
                    }
                }
            } else {
                println!("sketch cancelled");
            }
            Ok(())
        }
        Cmd::Snip {
            out,
            timeout_ms,
            prompt,
            handler,
            hud,
        } => {
            let res: SnipResult = unwrap_data(exec_req(
                &cli,
                pipe,
                Request::Snip {
                    out: out.clone(),
                    timeout_ms: *timeout_ms,
                    chain_prompt: *prompt,
                    handler: handler.clone(),
                    hud: *hud,
                },
            )?)?;
            if cli.json {
                println!("{}", serde_json::to_string(&res).unwrap());
            } else if res.committed {
                println!(
                    "snip saved {} ({}x{} at {},{})",
                    res.path, res.width, res.height, res.rect.x, res.rect.y
                );
            } else {
                println!("snip cancelled");
            }
            Ok(())
        }
        Cmd::Pick {
            no_copy,
            timeout_ms,
        } => {
            let res: PickResult = unwrap_data(exec_req(
                &cli,
                pipe,
                Request::Pick {
                    copy: !*no_copy,
                    timeout_ms: *timeout_ms,
                },
            )?)?;
            if cli.json {
                println!("{}", serde_json::to_string(&res).unwrap());
            } else if res.committed {
                println!(
                    "{} rgb({},{},{}) @({},{}) hwnd=0x{:X} \"{}\"{}",
                    res.hex,
                    res.r,
                    res.g,
                    res.b,
                    res.x,
                    res.y,
                    res.hwnd,
                    res.title,
                    if res.copied { " [copied]" } else { "" }
                );
            } else {
                println!("pick cancelled");
            }
            Ok(())
        }
        Cmd::Hud {
            title,
            text,
            ttl_ms,
            x,
            y,
        } => {
            let res: HudResult = unwrap_data(exec_req(
                &cli,
                pipe,
                Request::Hud {
                    title: title.clone(),
                    text: text.clone(),
                    ttl_ms: *ttl_ms,
                    x: *x,
                    y: *y,
                },
            )?)?;
            if cli.json {
                println!("{}", serde_json::to_string(&res).unwrap());
            } else {
                println!("hud shown ({}ms)", res.ttl_ms);
            }
            Ok(())
        }
        Cmd::Hotkey {
            binds,
            handler,
            hud,
            duration_ms,
        } => handle_hotkey(&cli, pipe, binds, handler.as_deref(), *hud, *duration_ms),
        Cmd::Indicator {
            style,
            model,
            width,
            height,
            bust,
            chibi,
            label,
            x,
            y,
            duration_ms,
        } => {
            if let Some(m) = model {
                let form = if *chibi {
                    winctl_core::model3d::FormMode::Chibi
                } else if *bust {
                    winctl_core::model3d::FormMode::Bust
                } else {
                    winctl_core::model3d::FormMode::Full
                };
                run_model3d_indicator(
                    std::path::Path::new(m),
                    *width,
                    *height,
                    form,
                    label,
                    *x,
                    *y,
                    *duration_ms,
                    true,
                    |_| {},
                )
            } else {
                run_indicator(style, label, *x, *y, *duration_ms)
            }
        }
        Cmd::Live {
            style,
            model,
            width,
            height,
            bust,
            chibi,
            label,
            handler,
            hud,
        } => {
            let form = if *chibi {
                winctl_core::model3d::FormMode::Chibi
            } else if *bust {
                winctl_core::model3d::FormMode::Bust
            } else {
                winctl_core::model3d::FormMode::Full
            };
            handle_live(
                &cli,
                pipe,
                style,
                model.as_deref(),
                *width,
                *height,
                form,
                label,
                handler.as_deref(),
                *hud,
            )
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_live(
    cli: &Cli,
    pipe: &str,
    style: &str,
    model: Option<&str>,
    width: i32,
    height: i32,
    form: winctl_core::model3d::FormMode,
    label: &str,
    handler: Option<&str>,
    hud: bool,
) -> Result<(), WinCtlError> {
    let binds = vec![
        "alt+shift+space=prompt".to_string(),
        "alt+shift+s=sketch".to_string(),
        "alt+shift+x=snip".to_string(),
        "alt+shift+c=pick".to_string(),
    ];
    let (tx, rx) = std::sync::mpsc::channel::<i32>();
    let tx_tray = tx.clone();

    let st_s = style.to_string();
    let lb_s = label.to_string();
    let model_owned = model.map(String::from);
    let ind_thread = std::thread::spawn(move || {
        if let Some(mp) = model_owned {
            if let Err(e) = run_model3d_indicator(
                std::path::Path::new(&mp),
                width,
                height,
                form,
                &lb_s,
                -1,
                -1,
                0,
                true,
                move |action_id| {
                    let _ = tx_tray.send(action_id);
                },
            ) {
                eprintln!("3d model load error: {e}");
            }
        } else {
            let _ = run_indicator_with_tray(&st_s, &lb_s, -1, -1, 0, true, move |action_id| {
                let _ = tx_tray.send(action_id);
            });
        }
    });

    let mut specs = Vec::new();
    let mut actions: Vec<(String, String)> = Vec::new();
    for (idx, b) in binds.iter().enumerate() {
        let (chord, act) = b.split_once('=').unwrap();
        specs.push(parse_hotkey_spec((idx + 1) as i32, chord)?);
        actions.push((chord.to_string(), act.to_string()));
    }
    let hk = HotkeyHandle::start(&specs, move |id| {
        let _ = tx.send(id);
    })?;

    println!(
        "winctl live active (style={style}, tray=on, hotkeys={}/4: Alt+Shift+Space=prompt, Alt+Shift+S=sketch, Alt+Shift+X=snip, Alt+Shift+C=pick)",
        hk.registered
    );

    while !ind_thread.is_finished() {
        if let Ok(id) = rx.recv_timeout(std::time::Duration::from_millis(120)) {
            if id == 5 {
                // Tray "Show System Status HUD"
                let aud = winctl_core::hardware::audio_list(false)
                    .ok()
                    .and_then(|v| v.into_iter().find(|a| a.default))
                    .map(|a| format!("Audio: {}%{}", a.volume_pct, if a.muted { " (muted)" } else { "" }))
                    .unwrap_or_else(|| "Audio: n/a".to_string());
                let disp = winctl_core::hardware::display_list()
                    .into_iter()
                    .next()
                    .map(|d| format!("Display: {}%", d.brightness_pct))
                    .unwrap_or_else(|| "Display: n/a".to_string());
                let wifi = winctl_core::hardware::wifi_status()
                    .into_iter()
                    .next()
                    .map(|w| format!("Wi-Fi: {} ({}%)", w.ssid, w.signal_pct))
                    .unwrap_or_else(|| "Wi-Fi: none".to_string());
                let auth_st = winctl_core::auth::AuthGuard::new().status();
                let summary = format!(
                    "{wifi}\n{aud}  |  {disp}\nPasskey: enrolled={} unlocked={}\nHotkeys: Alt+Shift+Space/S/X/C",
                    auth_st.enrolled, auth_st.unlocked
                );
                winctl_core::overlay::show_hud_async("winctl · live status", &summary, 5000, -1, -1);
                continue;
            }
            if let Some((chord, act)) = actions.get((id - 1) as usize) {
                if act == "prompt" {
                    // Open prompt UI immediately, then dispatch handler asynchronously so hotkeys/Machitan never freeze!
                    match winctl_core::overlay::run_prompt_ui(
                        &format!("winctl prompt ({chord})"),
                        "",
                        false,
                        0,
                        None,
                        handler,
                    ) {
                        Ok(mut res) if res.submitted && !res.text.trim().is_empty() => {
                            let h_owned = handler.map(String::from);
                            std::thread::spawn(move || {
                                let _ = winctl_core::overlay::dispatch_prompt_payload(
                                    h_owned.as_deref(),
                                    &mut res,
                                    hud,
                                );
                                println!("{}", serde_json::to_string(&res).unwrap_or_default());
                            });
                        }
                        Ok(res) => {
                            println!("{}", serde_json::to_string(&res).unwrap_or_default());
                        }
                        Err(e) => {
                            eprintln!("prompt error: {e}");
                        }
                    }
                    continue;
                }
                let req = match act.as_str() {
                    "sketch" => Request::Sketch {
                        out: std::env::temp_dir()
                            .join(format!("winctl_sketch_{}.png", winctl_core::logging::now_ms()))
                            .to_string_lossy()
                            .to_string(),
                        full_screen: false,
                        padding: 48,
                        timeout_ms: 0,
                        handler: handler.map(String::from),
                        hud,
                    },
                    "snip" => Request::Snip {
                        out: std::env::temp_dir()
                            .join(format!("winctl_snip_{}.png", winctl_core::logging::now_ms()))
                            .to_string_lossy()
                            .to_string(),
                        timeout_ms: 0,
                        chain_prompt: false,
                        handler: handler.map(String::from),
                        hud,
                    },
                    _ => Request::Pick {
                        copy: true,
                        timeout_ms: 0,
                    },
                };
                if let Ok(resp) = exec_req(cli, pipe, req) {
                    println!("{}", serde_json::to_string(&resp).unwrap_or_default());
                }
            }
        }
    }

    hk.stop();
    let _ = ind_thread.join();
    Ok(())
}

fn handle_hotkey(
    cli: &Cli,
    pipe: &str,
    binds: &[String],
    handler: Option<&str>,
    hud: bool,
    duration_ms: u64,
) -> Result<(), WinCtlError> {
    let mut specs = Vec::new();
    let mut actions: Vec<(String, String)> = Vec::new();
    for (idx, b) in binds.iter().enumerate() {
        let Some((chord, act)) = b.split_once('=') else {
            return Err(WinCtlError::invalid(format!(
                "invalid --bind '{b}'; expected chord=action"
            )));
        };
        specs.push(parse_hotkey_spec((idx + 1) as i32, chord)?);
        actions.push((chord.trim().to_string(), act.trim().to_string()));
    }

    let (tx, rx) = std::sync::mpsc::channel::<i32>();
    let handle = HotkeyHandle::start(&specs, move |id| {
        let _ = tx.send(id);
    })?;

    if cli.json {
        println!(
            "{}",
            serde_json::json!({ "listening": true, "registered": handle.registered, "binds": binds })
        );
    } else {
        println!("hotkey listener active ({}/{} registered)", handle.registered, specs.len());
    }

    let deadline = if duration_ms > 0 {
        Some(std::time::Instant::now() + std::time::Duration::from_millis(duration_ms))
    } else {
        None
    };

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

        if let Ok(id) = rx.recv_timeout(slice) {
            if let Some((chord, act)) = actions.get((id - 1) as usize) {
                let req = match act.to_ascii_lowercase().as_str() {
                    "prompt" => Request::Prompt {
                        header: format!("winctl prompt ({chord})"),
                        initial: String::new(),
                        at_cursor: false,
                        timeout_ms: 0,
                        attachment: None,
                        handler: handler.map(String::from),
                        hud,
                    },
                    "sketch" => Request::Sketch {
                        out: std::env::temp_dir()
                            .join(format!("winctl_sketch_{}.png", winctl_core::logging::now_ms()))
                            .to_string_lossy()
                            .to_string(),
                        full_screen: false,
                        padding: 48,
                        timeout_ms: 0,
                        handler: handler.map(String::from),
                        hud,
                    },
                    "snip" => Request::Snip {
                        out: std::env::temp_dir()
                            .join(format!("winctl_snip_{}.png", winctl_core::logging::now_ms()))
                            .to_string_lossy()
                            .to_string(),
                        timeout_ms: 0,
                        chain_prompt: false,
                        handler: handler.map(String::from),
                        hud,
                    },
                    "pick" => Request::Pick {
                        copy: true,
                        timeout_ms: 0,
                    },
                    other => Request::RegistryRun {
                        name: other.to_string(),
                        args: Vec::new(),
                        passkey: None,
                    },
                };
                if let Ok(resp) = exec_req(cli, pipe, req) {
                    println!("{}", serde_json::to_string(&resp).unwrap_or_default());
                }
            }
        }
    }

    handle.stop();
    Ok(())
}

fn handle_policy(cli: &Cli, pipe: &str, action: &PolicyCmd) -> Result<(), WinCtlError> {
    match action {
        PolicyCmd::Show => {
            let cfg: PolicyConfig = unwrap_data(exec_req(cli, pipe, Request::PolicyShow)?)?;
            println!("{}", serde_json::to_string_pretty(&cfg).unwrap());
            Ok(())
        }
        PolicyCmd::Set {
            block_synthetic_web_ui,
            enforce_native_media_open,
            require_registered_launch,
            deny_program,
            allow_program,
            passkey,
        } => {
            let patch = PolicyPatch {
                block_synthetic_web_ui: *block_synthetic_web_ui,
                enforce_native_media_open: *enforce_native_media_open,
                require_registered_launch: *require_registered_launch,
                add_denied_program: deny_program.clone(),
                remove_denied_program: allow_program.clone(),
            };
            let cfg: PolicyConfig = unwrap_data(exec_req(
                cli,
                pipe,
                Request::PolicySet {
                    patch,
                    passkey: passkey.clone(),
                },
            )?)?;
            println!("{}", serde_json::to_string_pretty(&cfg).unwrap());
            Ok(())
        }
        PolicyCmd::Reset { passkey } => {
            let cfg: PolicyConfig = unwrap_data(exec_req(
                cli,
                pipe,
                Request::PolicyReset {
                    passkey: passkey.clone(),
                },
            )?)?;
            println!("{}", serde_json::to_string_pretty(&cfg).unwrap());
            Ok(())
        }
        PolicyCmd::Export { out } => {
            let cfg: PolicyConfig = unwrap_data(exec_req(
                cli,
                pipe,
                Request::PolicyExport { out: out.clone() },
            )?)?;
            if out.is_some() && !cli.json {
                println!("exported policy to {}", out.as_deref().unwrap_or(""));
            } else {
                println!("{}", serde_json::to_string_pretty(&cfg).unwrap());
            }
            Ok(())
        }
        PolicyCmd::Import { file, passkey } => {
            let raw = match file {
                Some(p) => std::fs::read_to_string(p)?,
                None => {
                    let mut buf = String::new();
                    io::stdin().read_to_string(&mut buf)?;
                    buf
                }
            };
            let cfg: PolicyConfig = unwrap_data(exec_req(
                cli,
                pipe,
                Request::PolicyImport {
                    json: raw,
                    passkey: passkey.clone(),
                },
            )?)?;
            println!("{}", serde_json::to_string_pretty(&cfg).unwrap());
            Ok(())
        }
    }
}

fn handle_audio(cli: &Cli, pipe: &str, action: &AudioCmd) -> Result<(), WinCtlError> {
    match action {
        AudioCmd::List { capture } => {
            let eps: Vec<AudioEndpoint> =
                unwrap_data(exec_req(cli, pipe, Request::AudioList { capture: *capture })?)?;
            if cli.json {
                println!("{}", serde_json::to_string(&eps).unwrap());
            } else {
                print!("{}", format::format_audio_list(&eps));
            }
            Ok(())
        }
        AudioCmd::Volume {
            level,
            device,
            capture,
        } => {
            let ep: AudioEndpoint = unwrap_data(exec_req(
                cli,
                pipe,
                Request::AudioVolume {
                    level: *level,
                    device: device.clone(),
                    capture: *capture,
                },
            )?)?;
            print_val(cli.json, &ep, format::format_audio_one);
            Ok(())
        }
        AudioCmd::Mute {
            mode,
            device,
            capture,
        } => {
            let ep: AudioEndpoint = unwrap_data(exec_req(
                cli,
                pipe,
                Request::AudioMute {
                    mode: mode.clone(),
                    device: device.clone(),
                    capture: *capture,
                },
            )?)?;
            print_val(cli.json, &ep, format::format_audio_one);
            Ok(())
        }
    }
}

fn handle_display(cli: &Cli, pipe: &str, action: &DisplayCmd) -> Result<(), WinCtlError> {
    match action {
        DisplayCmd::List => {
            let ds: Vec<DisplayInfo> =
                unwrap_data(exec_req(cli, pipe, Request::DisplayList)?)?;
            if cli.json {
                println!("{}", serde_json::to_string(&ds).unwrap());
            } else {
                print!("{}", format::format_displays(&ds));
            }
            Ok(())
        }
        DisplayCmd::Brightness {
            level,
            index,
            method,
        } => {
            let res: BrightnessSetResult = unwrap_data(exec_req(
                cli,
                pipe,
                Request::DisplayBrightness {
                    index: *index,
                    level: *level,
                    method: method.clone(),
                },
            )?)?;
            print_val(cli.json, &res, format::format_brightness_set);
            Ok(())
        }
        DisplayCmd::VcpGet { code, index } => {
            let c = parse_u8_code(code)?;
            let res: VcpValue = unwrap_data(exec_req(
                cli,
                pipe,
                Request::DisplayVcpGet {
                    index: *index,
                    code: c,
                },
            )?)?;
            print_val(cli.json, &res, format::format_vcp);
            Ok(())
        }
        DisplayCmd::VcpSet {
            code,
            value,
            index,
            passkey,
        } => {
            let c = parse_u8_code(code)?;
            let res: VcpValue = unwrap_data(exec_req(
                cli,
                pipe,
                Request::DisplayVcpSet {
                    index: *index,
                    code: c,
                    value: *value,
                    passkey: passkey.clone(),
                },
            )?)?;
            print_val(cli.json, &res, format::format_vcp);
            Ok(())
        }
    }
}

fn handle_wifi(cli: &Cli, pipe: &str, action: &WifiCmd) -> Result<(), WinCtlError> {
    match action {
        WifiCmd::Status => {
            let ifaces: Vec<WifiInterface> =
                unwrap_data(exec_req(cli, pipe, Request::WifiStatus)?)?;
            if cli.json {
                println!("{}", serde_json::to_string(&ifaces).unwrap());
            } else {
                print!("{}", format::format_wifi_status(&ifaces));
            }
            Ok(())
        }
        WifiCmd::Networks { scan } => {
            let nets: Vec<WifiNetwork> =
                unwrap_data(exec_req(cli, pipe, Request::WifiNetworks { scan: *scan })?)?;
            if cli.json {
                println!("{}", serde_json::to_string(&nets).unwrap());
            } else {
                print!("{}", format::format_wifi_networks(&nets));
            }
            Ok(())
        }
        WifiCmd::Connect { profile, passkey } => {
            let val: serde_json::Value = unwrap_data(exec_req(
                cli,
                pipe,
                Request::WifiConnect {
                    profile: profile.clone(),
                    passkey: passkey.clone(),
                },
            )?)?;
            if cli.json {
                println!("{}", serde_json::to_string(&val).unwrap());
            } else {
                println!("wifi connecting to '{profile}'");
            }
            Ok(())
        }
        WifiCmd::Disconnect { passkey } => {
            let val: serde_json::Value = unwrap_data(exec_req(
                cli,
                pipe,
                Request::WifiDisconnect {
                    passkey: passkey.clone(),
                },
            )?)?;
            if cli.json {
                println!("{}", serde_json::to_string(&val).unwrap());
            } else {
                println!("wifi disconnected");
            }
            Ok(())
        }
        WifiCmd::Radio { state, passkey } => {
            let enable = match state.to_ascii_lowercase().as_str() {
                "on" | "1" | "true" | "enable" => true,
                "off" | "0" | "false" | "disable" => false,
                _ => return Err(WinCtlError::invalid("radio state must be on or off")),
            };
            let val: serde_json::Value = unwrap_data(exec_req(
                cli,
                pipe,
                Request::WifiRadio {
                    enable,
                    passkey: passkey.clone(),
                },
            )?)?;
            if cli.json {
                println!("{}", serde_json::to_string(&val).unwrap());
            } else {
                println!("wifi radio={}", if enable { "on" } else { "off" });
            }
            Ok(())
        }
    }
}

fn handle_net(cli: &Cli, pipe: &str, action: &NetCmd) -> Result<(), WinCtlError> {
    match action {
        NetCmd::List { loopback } => {
            let adapters: Vec<NetAdapter> = unwrap_data(exec_req(
                cli,
                pipe,
                Request::NetList {
                    loopback: *loopback,
                },
            )?)?;
            if cli.json {
                println!("{}", serde_json::to_string(&adapters).unwrap());
            } else {
                print!("{}", format::format_net_list(&adapters));
            }
            Ok(())
        }
        NetCmd::Enable { adapter, passkey } => {
            let val: serde_json::Value = unwrap_data(exec_req(
                cli,
                pipe,
                Request::NetSetState {
                    adapter: adapter.clone(),
                    enable: true,
                    passkey: passkey.clone(),
                },
            )?)?;
            if cli.json {
                println!("{}", serde_json::to_string(&val).unwrap());
            } else {
                println!("enabled adapter '{}'", val["adapter"].as_str().unwrap_or(adapter));
            }
            Ok(())
        }
        NetCmd::Disable { adapter, passkey } => {
            let val: serde_json::Value = unwrap_data(exec_req(
                cli,
                pipe,
                Request::NetSetState {
                    adapter: adapter.clone(),
                    enable: false,
                    passkey: passkey.clone(),
                },
            )?)?;
            if cli.json {
                println!("{}", serde_json::to_string(&val).unwrap());
            } else {
                println!("disabled adapter '{}'", val["adapter"].as_str().unwrap_or(adapter));
            }
            Ok(())
        }
    }
}

fn handle_registry(cli: &Cli, pipe: &str, action: &RegistryCmd) -> Result<(), WinCtlError> {
    match action {
        RegistryCmd::Add {
            name,
            kind,
            command,
            args,
            cwd,
            url,
            cdp_port,
            proxy,
            no_proxy,
            env_pairs,
            tags,
            requires_elevation,
            disabled,
            description,
        } => {
            let mut env_map = BTreeMap::new();
            for pair in env_pairs {
                let Some((k, v)) = pair.split_once('=') else {
                    return Err(WinCtlError::invalid(format!(
                        "invalid --env '{pair}'; expected KEY=VALUE"
                    )));
                };
                env_map.insert(k.to_string(), v.to_string());
            }
            let entry = RegistryEntry {
                name: name.clone(),
                kind: EntryKind::parse(kind)?,
                command: command.clone(),
                args: args.clone(),
                cwd: cwd.clone(),
                url: url.clone(),
                cdp_port: *cdp_port,
                proxy_ref: proxy.clone(),
                no_proxy: no_proxy.clone(),
                env: env_map,
                tags: tags.clone(),
                requires_elevation: *requires_elevation,
                enabled: !*disabled,
                description: description.clone(),
                updated_ms: 0,
            };
            let saved: RegistryEntry =
                unwrap_data(exec_req(cli, pipe, Request::RegistryAdd { entry })?)?;
            if cli.json {
                println!("{}", serde_json::to_string(&saved).unwrap());
            } else {
                println!("registered '{}' ({:?})", saved.name, saved.kind);
            }
            Ok(())
        }
        RegistryCmd::List { kind, tag } => {
            let parsed_kind = match kind {
                Some(k) => Some(EntryKind::parse(k)?),
                None => None,
            };
            let entries: Vec<RegistryEntry> = unwrap_data(exec_req(
                cli,
                pipe,
                Request::RegistryList {
                    kind: parsed_kind,
                    tag: tag.clone(),
                },
            )?)?;
            if cli.json {
                println!("{}", serde_json::to_string(&entries).unwrap());
            } else {
                print!("{}", format::format_registry_list(&entries));
            }
            Ok(())
        }
        RegistryCmd::Get { name } => {
            let entry: RegistryEntry = unwrap_data(exec_req(
                cli,
                pipe,
                Request::RegistryGet { name: name.clone() },
            )?)?;
            println!("{}", serde_json::to_string_pretty(&entry).unwrap());
            Ok(())
        }
        RegistryCmd::Rm { name } => {
            let removed: RegistryEntry = unwrap_data(exec_req(
                cli,
                pipe,
                Request::RegistryRemove { name: name.clone() },
            )?)?;
            if cli.json {
                println!("{}", serde_json::to_string(&removed).unwrap());
            } else {
                println!("removed '{}'", removed.name);
            }
            Ok(())
        }
        RegistryCmd::DefaultProxy { name } => {
            let val: serde_json::Value = unwrap_data(exec_req(
                cli,
                pipe,
                Request::RegistryDefaultProxy { name: name.clone() },
            )?)?;
            if cli.json {
                println!("{}", serde_json::to_string(&val).unwrap());
            } else {
                println!("default_proxy={:?}", val["default_proxy"]);
            }
            Ok(())
        }
        RegistryCmd::HandlerStatus => {
            let st: winctl_core::registry::HandlerStatus =
                unwrap_data(exec_req(cli, pipe, Request::RegistryHandlerStatus)?)?;
            if cli.json {
                println!("{}", serde_json::to_string(&st).unwrap());
            } else {
                println!(
                    "active={}  chain=[{}]  available=[{}]",
                    st.active_handler.as_deref().unwrap_or("auto"),
                    st.resolved_chain.join(" -> "),
                    st.available_handlers.join(", ")
                );
            }
            Ok(())
        }
        RegistryCmd::HandlerSet { name } => {
            let st: winctl_core::registry::HandlerStatus = unwrap_data(exec_req(
                cli,
                pipe,
                Request::RegistryHandlerSet { name: name.clone() },
            )?)?;
            if cli.json {
                println!("{}", serde_json::to_string(&st).unwrap());
            } else {
                println!(
                    "active={}  chain=[{}]",
                    st.active_handler.as_deref().unwrap_or("auto"),
                    st.resolved_chain.join(" -> ")
                );
            }
            Ok(())
        }
        RegistryCmd::HandlerFallback { chain } => {
            let st: winctl_core::registry::HandlerStatus = unwrap_data(exec_req(
                cli,
                pipe,
                Request::RegistryHandlerFallback {
                    chain: chain.clone(),
                },
            )?)?;
            if cli.json {
                println!("{}", serde_json::to_string(&st).unwrap());
            } else {
                println!(
                    "fallback=[{}]  resolved=[{}]",
                    st.fallback_chain.join(" -> "),
                    st.resolved_chain.join(" -> ")
                );
            }
            Ok(())
        }
        RegistryCmd::Export {
            out,
            include_secrets,
        } => {
            let doc: RegistryDocument = unwrap_data(exec_req(
                cli,
                pipe,
                Request::RegistryExport {
                    out: out.clone(),
                    include_secrets: *include_secrets,
                },
            )?)?;
            if out.is_some() && !cli.json {
                println!(
                    "exported {} entries to {}",
                    doc.entries.len(),
                    out.as_deref().unwrap_or("")
                );
            } else {
                println!("{}", serde_json::to_string_pretty(&doc).unwrap());
            }
            Ok(())
        }
        RegistryCmd::Import { file, replace } => {
            let raw = match file {
                Some(p) => std::fs::read_to_string(p)?,
                None => {
                    let mut buf = String::new();
                    io::stdin().read_to_string(&mut buf)?;
                    buf
                }
            };
            let res: ImportResult = unwrap_data(exec_req(
                cli,
                pipe,
                Request::RegistryImport {
                    json: raw,
                    replace: *replace,
                },
            )?)?;
            print_val(cli.json, &res, format::format_import);
            Ok(())
        }
        RegistryCmd::Run {
            name,
            passkey,
            args,
        } => {
            let res: ToolRunResult = unwrap_data(exec_req(
                cli,
                pipe,
                Request::RegistryRun {
                    name: name.clone(),
                    args: args.clone(),
                    passkey: passkey.clone(),
                },
            )?)?;
            if cli.json {
                println!("{}", serde_json::to_string(&res).unwrap());
            } else {
                print!("{}", format::format_tool_run(&res));
            }
            Ok(())
        }
    }
}

fn handle_auth(cli: &Cli, pipe: &str, action: &AuthCmd) -> Result<(), WinCtlError> {
    match action {
        AuthCmd::Status => {
            let st: AuthStatus = unwrap_data(exec_req(cli, pipe, Request::AuthStatus)?)?;
            print_val(cli.json, &st, format::format_auth_status);
            Ok(())
        }
        AuthCmd::Enroll {
            issuer,
            account,
            secret,
            force,
        } => {
            let res: EnrollResult = unwrap_data(exec_req(
                cli,
                pipe,
                Request::AuthEnroll {
                    issuer: issuer.clone(),
                    account: account.clone(),
                    secret_base32: secret.clone(),
                    force: *force,
                },
            )?)?;
            print_val(cli.json, &res, format::format_enroll);
            Ok(())
        }
        AuthCmd::Verify { code } => {
            let val: serde_json::Value = unwrap_data(exec_req(
                cli,
                pipe,
                Request::AuthVerify { code: code.clone() },
            )?)?;
            let ok = val["valid"].as_bool().unwrap_or(false);
            if cli.json {
                println!("{}", serde_json::to_string(&val).unwrap());
            } else {
                println!("valid={ok}");
            }
            if ok {
                Ok(())
            } else {
                Err(WinCtlError::new(
                    ErrorCode::ElevationMismatch,
                    "invalid passkey code",
                ))
            }
        }
        AuthCmd::Unlock { code, ttl_secs } => {
            let res: UnlockResult = unwrap_data(exec_req(
                cli,
                pipe,
                Request::AuthUnlock {
                    code: code.clone(),
                    ttl_secs: *ttl_secs,
                },
            )?)?;
            print_val(cli.json, &res, format::format_unlock);
            Ok(())
        }
        AuthCmd::Lock => {
            let val: serde_json::Value = unwrap_data(exec_req(cli, pipe, Request::AuthLock)?)?;
            if cli.json {
                println!("{}", serde_json::to_string(&val).unwrap());
            } else {
                println!("elevation lease locked");
            }
            Ok(())
        }
        AuthCmd::Revoke { code, force } => {
            let val: serde_json::Value = unwrap_data(exec_req(
                cli,
                pipe,
                Request::AuthRevoke {
                    code: code.clone(),
                    force: *force,
                },
            )?)?;
            if cli.json {
                println!("{}", serde_json::to_string(&val).unwrap());
            } else {
                println!("passkey revoked");
            }
            Ok(())
        }
    }
}

fn handle_elevate(cli: &Cli, pipe: &str, code: &str, args: &[String]) -> Result<(), WinCtlError> {
    let _: UnlockResult = unwrap_data(exec_req(
        cli,
        pipe,
        Request::AuthUnlock {
            code: code.to_string(),
            ttl_secs: 60,
        },
    )?)?;
    let exe = std::env::current_exe()?;
    let joined = args
        .iter()
        .map(|a| {
            if a.contains(' ') {
                format!("\"{a}\"")
            } else {
                a.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ");
    let verb = to_wide("runas");
    let file_w = to_wide(&exe.to_string_lossy());
    let params_w = to_wide(&joined);
    let hinst = unsafe {
        ShellExecuteW(
            None,
            PCWSTR(verb.as_ptr()),
            PCWSTR(file_w.as_ptr()),
            PCWSTR(params_w.as_ptr()),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    if (hinst.0 as isize) <= 32 {
        return Err(WinCtlError::new(
            ErrorCode::ElevationMismatch,
            format!("ShellExecuteW(runas) declined or failed (code {})", hinst.0 as isize),
        ));
    }
    if cli.json {
        println!(
            "{}",
            serde_json::json!({ "elevated_launch": true, "args": args })
        );
    } else {
        println!("launched elevated: winctl {joined}");
    }
    Ok(())
}

fn to_wide(s: &str) -> Vec<u16> {
    std::ffi::OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

fn parse_u8_code(s: &str) -> Result<u8, WinCtlError> {
    let t = s.trim();
    if let Some(hex) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        u8::from_str_radix(hex, 16)
            .map_err(|_| WinCtlError::invalid(format!("invalid hex VCP code '{s}'")))
    } else {
        t.parse::<u8>()
            .map_err(|_| WinCtlError::invalid(format!("invalid VCP code '{s}'")))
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
