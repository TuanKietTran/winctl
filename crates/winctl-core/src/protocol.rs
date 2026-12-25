use serde::{Deserialize, Serialize};

use crate::error::ErrorCode;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub fn from_ltrb(l: i32, t: i32, r: i32, b: i32) -> Self {
        Self {
            x: l,
            y: t,
            w: (r - l).max(0),
            h: (b - t).max(0),
        }
    }

    pub fn center(&self) -> (i32, i32) {
        (self.x + self.w / 2, self.y + self.h / 2)
    }

    pub fn is_empty(&self) -> bool {
        self.w <= 0 || self.h <= 0
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WindowInfo {
    pub hwnd: u64,
    pub hwnd_hex: String,
    pub pid: u32,
    pub exe: String,
    pub title: String,
    pub class_name: String,
    pub framework: String,
    pub rect: Rect,
    pub active: bool,
    pub minimized: bool,
    pub elevated: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WindowTarget {
    #[serde(default)]
    pub hwnd: Option<u64>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub pid: Option<u32>,
    #[serde(default)]
    pub exe: Option<String>,
    #[serde(default)]
    pub cdp: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum InputMode {
    #[default]
    Auto,
    Uia,
    Background,
    Foreground,
    Cdp,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MouseButton {
    #[default]
    Left,
    Right,
    Middle,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ElementInfo {
    pub id: String,
    pub role: String,
    pub name: String,
    #[serde(skip_serializing_if = "String::is_empty", default)]
    pub automation_id: String,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub value: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub checked: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub selected: Option<bool>,
    pub enabled: bool,
    pub offscreen: bool,
    pub rect: Rect,
    pub depth: u32,
    pub actions: Vec<String>,
    #[serde(skip_serializing, default)]
    pub runtime_id: Vec<i32>,
    #[serde(skip_serializing, default)]
    pub backend_node_id: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Snapshot {
    pub snapshot_id: String,
    pub backend: String,
    pub window: WindowInfo,
    pub elapsed_ms: u64,
    pub total_nodes: usize,
    pub truncated: bool,
    pub elements: Vec<ElementInfo>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub diff: Option<SnapshotDiff>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotDiff {
    pub previous_id: String,
    pub added: Vec<ElementInfo>,
    pub changed: Vec<ElementChange>,
    pub removed_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ElementChange {
    pub id: String,
    pub role: String,
    pub name: String,
    pub field: String,
    pub before: String,
    pub after: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActionResult {
    pub ok: bool,
    pub action: String,
    pub tier: String,
    pub hwnd: u64,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub target_ref: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub point: Option<(i32, i32)>,
    pub elapsed_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShotResult {
    pub path: String,
    pub width: u32,
    pub height: u32,
    pub orig_width: u32,
    pub orig_height: u32,
    pub scale: f64,
    pub origin: (i32, i32),
    pub som_count: usize,
    pub elapsed_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub hwnd: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub snapshot_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WaitResult {
    pub matched: bool,
    pub condition: String,
    pub elapsed_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    Foreground,
    Focus,
    Create,
    Destroy,
    Show,
    Hide,
    Title,
    Value,
    MoveSize,
    Minimize,
    Restore,
    Frame,
    Cdp,
}

impl EventKind {
    pub fn as_abi_id(self) -> u32 {
        match self {
            EventKind::Foreground => 1,
            EventKind::Focus => 2,
            EventKind::Create => 3,
            EventKind::Destroy => 4,
            EventKind::Show => 5,
            EventKind::Hide => 6,
            EventKind::Title => 7,
            EventKind::Value => 8,
            EventKind::MoveSize => 9,
            EventKind::Minimize => 10,
            EventKind::Restore => 11,
            EventKind::Frame => 12,
            EventKind::Cdp => 13,
        }
    }

    pub fn mask_bit(self) -> u32 {
        1u32 << self.as_abi_id()
    }

    pub fn parse_name(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "foreground" | "fg" => Some(Self::Foreground),
            "focus" => Some(Self::Focus),
            "create" => Some(Self::Create),
            "destroy" => Some(Self::Destroy),
            "show" => Some(Self::Show),
            "hide" => Some(Self::Hide),
            "title" | "name" => Some(Self::Title),
            "value" => Some(Self::Value),
            "move" | "size" | "move_size" | "movesize" => Some(Self::MoveSize),
            "minimize" => Some(Self::Minimize),
            "restore" => Some(Self::Restore),
            "frame" => Some(Self::Frame),
            "cdp" => Some(Self::Cdp),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DesktopEvent {
    pub seq: u64,
    pub ts_ms: u64,
    pub kind: EventKind,
    pub hwnd: u64,
    pub pid: u32,
    pub tid: u32,
    pub id_object: i32,
    pub id_child: i32,
    #[serde(skip_serializing_if = "String::is_empty", default)]
    pub title: String,
    #[serde(skip_serializing_if = "String::is_empty", default)]
    pub exe: String,
    pub rect: Rect,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub detail: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WatchOptions {
    #[serde(default)]
    pub target: WindowTarget,
    #[serde(default)]
    pub event_mask: u32,
    #[serde(default)]
    pub debounce_ms: u64,
    #[serde(default)]
    pub frame_ms: u64,
    #[serde(default)]
    pub max_events: Option<u64>,
    #[serde(default)]
    pub duration_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CdpTarget {
    pub id: String,
    #[serde(rename = "type")]
    pub target_type: String,
    pub title: String,
    pub url: String,
    #[serde(default)]
    pub ws_url: String,
    pub port: u16,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchStepResult {
    pub index: usize,
    pub op: String,
    pub ok: bool,
    pub elapsed_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub data: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub error: Option<ErrorPayload>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchResult {
    pub ok: bool,
    pub completed: usize,
    pub total: usize,
    pub elapsed_ms: u64,
    pub steps: Vec<BatchStepResult>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DaemonStatus {
    pub running: bool,
    pub pid: u32,
    pub pipe: String,
    pub uptime_secs: u64,
    pub requests_served: u64,
    pub cached_snapshots: usize,
    pub cached_refs: usize,
    pub active_streams: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DoctorReport {
    pub ok: bool,
    pub version: String,
    pub abi_version: u32,
    pub pid: u32,
    pub elevated: bool,
    pub dpi_aware: bool,
    pub virtual_screen: Rect,
    pub uia_ok: bool,
    pub uia_init_ms: u64,
    pub winevent_ok: bool,
    pub visible_windows: usize,
    pub cdp_targets: usize,
    pub daemon_running: bool,
    pub log_file: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ErrorPayload {
    pub code: ErrorCode,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    Ping,
    Status,
    Shutdown,
    Windows {
        #[serde(default)]
        all: bool,
    },
    CdpTargets {
        #[serde(default)]
        ports: Vec<u16>,
    },
    Focus {
        target: WindowTarget,
    },
    Close {
        target: WindowTarget,
    },
    WindowState {
        target: WindowTarget,
        state: String,
    },
    WindowBounds {
        target: WindowTarget,
        #[serde(default)]
        x: Option<i32>,
        #[serde(default)]
        y: Option<i32>,
        #[serde(default)]
        w: Option<i32>,
        #[serde(default)]
        h: Option<i32>,
    },
    Open {
        target: String,
    },
    Launch {
        program: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default)]
        wait_ms: u64,
    },
    Snapshot {
        #[serde(default)]
        target: WindowTarget,
        #[serde(default = "default_true")]
        interactive: bool,
        #[serde(default = "default_depth")]
        max_depth: u32,
        #[serde(default = "default_max_nodes")]
        max_nodes: usize,
        #[serde(default)]
        diff: bool,
    },
    Click {
        #[serde(default)]
        ref_id: Option<String>,
        #[serde(default)]
        x: Option<i32>,
        #[serde(default)]
        y: Option<i32>,
        #[serde(default)]
        target: WindowTarget,
        #[serde(default)]
        mode: InputMode,
        #[serde(default)]
        button: MouseButton,
        #[serde(default)]
        double: bool,
        #[serde(default)]
        focus: bool,
        #[serde(default)]
        force: bool,
    },
    Type {
        #[serde(default)]
        ref_id: Option<String>,
        text: String,
        #[serde(default)]
        target: WindowTarget,
        #[serde(default)]
        mode: InputMode,
        #[serde(default)]
        clear: bool,
        #[serde(default)]
        enter: bool,
        #[serde(default)]
        focus: bool,
        #[serde(default)]
        force: bool,
    },
    Key {
        chord: String,
        #[serde(default)]
        target: WindowTarget,
        #[serde(default)]
        focus: bool,
        #[serde(default)]
        force: bool,
    },
    Scroll {
        #[serde(default)]
        ref_id: Option<String>,
        #[serde(default)]
        x: Option<i32>,
        #[serde(default)]
        y: Option<i32>,
        dy: i32,
        #[serde(default)]
        target: WindowTarget,
        #[serde(default)]
        mode: InputMode,
        #[serde(default)]
        focus: bool,
        #[serde(default)]
        force: bool,
    },
    Drag {
        from_x: i32,
        from_y: i32,
        to_x: i32,
        to_y: i32,
        #[serde(default = "default_drag_ms")]
        duration_ms: u64,
        #[serde(default)]
        target: WindowTarget,
        #[serde(default)]
        focus: bool,
        #[serde(default)]
        force: bool,
    },
    Navigate {
        url: String,
        cdp: String,
    },
    Eval {
        expr: String,
        cdp: String,
    },
    Shot {
        #[serde(default)]
        target: WindowTarget,
        out: String,
        #[serde(default)]
        screen: bool,
        #[serde(default = "default_max_dim")]
        max_dim: u32,
        #[serde(default)]
        som: bool,
    },
    Wait {
        #[serde(default)]
        target: WindowTarget,
        #[serde(default)]
        text: Option<String>,
        #[serde(default)]
        gone: Option<String>,
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        ms: Option<u64>,
        #[serde(default = "default_timeout_ms")]
        timeout_ms: u64,
    },
    Watch {
        #[serde(default)]
        opts: WatchOptions,
    },
    Batch {
        steps: Vec<Request>,
        #[serde(default)]
        continue_on_error: bool,
    },
    /* --- Native Hardware / Firmware --- */
    AudioList {
        #[serde(default)]
        capture: bool,
    },
    AudioVolume {
        level: u32,
        #[serde(default)]
        device: Option<String>,
        #[serde(default)]
        capture: bool,
    },
    AudioMute {
        mode: String,
        #[serde(default)]
        device: Option<String>,
        #[serde(default)]
        capture: bool,
    },
    DisplayList,
    DisplayBrightness {
        #[serde(default)]
        index: u32,
        level: u32,
        #[serde(default)]
        method: String,
    },
    DisplayVcpGet {
        #[serde(default)]
        index: u32,
        code: u8,
    },
    DisplayVcpSet {
        #[serde(default)]
        index: u32,
        code: u8,
        value: u32,
        #[serde(default)]
        passkey: Option<String>,
    },
    WifiStatus,
    WifiNetworks {
        #[serde(default)]
        scan: bool,
    },
    WifiConnect {
        profile: String,
        #[serde(default)]
        passkey: Option<String>,
    },
    WifiDisconnect {
        #[serde(default)]
        passkey: Option<String>,
    },
    WifiRadio {
        enable: bool,
        #[serde(default)]
        passkey: Option<String>,
    },
    NetList {
        #[serde(default)]
        loopback: bool,
    },
    NetSetState {
        adapter: String,
        enable: bool,
        #[serde(default)]
        passkey: Option<String>,
    },
    /* --- Extensible Registry (Services, Proxies, Tools, CDP) --- */
    RegistryAdd {
        entry: crate::registry::RegistryEntry,
    },
    RegistryRemove {
        name: String,
    },
    RegistryGet {
        name: String,
    },
    RegistryList {
        #[serde(default)]
        kind: Option<crate::registry::EntryKind>,
        #[serde(default)]
        tag: Option<String>,
    },
    RegistryDefaultProxy {
        #[serde(default)]
        name: Option<String>,
    },
    RegistryHandlerStatus,
    RegistryHandlerSet {
        #[serde(default)]
        name: Option<String>,
    },
    RegistryHandlerFallback {
        #[serde(default)]
        chain: Vec<String>,
    },
    RegistryExport {
        #[serde(default)]
        out: Option<String>,
        #[serde(default)]
        include_secrets: bool,
    },
    RegistryImport {
        json: String,
        #[serde(default)]
        replace: bool,
    },
    RegistryRun {
        name: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default)]
        passkey: Option<String>,
    },
    /* --- Controller Passkey Auth & Elevation Gate --- */
    AuthStatus,
    AuthEnroll {
        #[serde(default)]
        issuer: String,
        #[serde(default)]
        account: String,
        #[serde(default)]
        secret_base32: Option<String>,
        #[serde(default)]
        force: bool,
    },
    AuthVerify {
        code: String,
    },
    AuthUnlock {
        code: String,
        #[serde(default = "default_lease_secs")]
        ttl_secs: u64,
    },
    AuthLock,
    AuthRevoke {
        #[serde(default)]
        code: Option<String>,
        #[serde(default)]
        force: bool,
    },
    /* --- Hard Runtime Policy --- */
    PolicyShow,
    PolicySet {
        patch: crate::policy::PolicyPatch,
        #[serde(default)]
        passkey: Option<String>,
    },
    PolicyReset {
        #[serde(default)]
        passkey: Option<String>,
    },
    PolicyExport {
        #[serde(default)]
        out: Option<String>,
    },
    PolicyImport {
        json: String,
        #[serde(default)]
        passkey: Option<String>,
    },
    /* --- Native Anywhere Overlays (Prompt, Sketch, Snip, Pick, HUD) --- */
    Prompt {
        #[serde(default)]
        header: String,
        #[serde(default)]
        initial: String,
        #[serde(default)]
        at_cursor: bool,
        #[serde(default)]
        timeout_ms: u32,
        #[serde(default)]
        attachment: Option<String>,
        #[serde(default)]
        handler: Option<String>,
        #[serde(default)]
        hud: bool,
    },
    Sketch {
        out: String,
        #[serde(default)]
        full_screen: bool,
        #[serde(default = "default_sketch_pad")]
        padding: i32,
        #[serde(default)]
        timeout_ms: u32,
        #[serde(default)]
        handler: Option<String>,
        #[serde(default)]
        hud: bool,
    },
    Snip {
        out: String,
        #[serde(default)]
        timeout_ms: u32,
        #[serde(default)]
        chain_prompt: bool,
        #[serde(default)]
        handler: Option<String>,
        #[serde(default)]
        hud: bool,
    },
    Pick {
        #[serde(default = "default_true")]
        copy: bool,
        #[serde(default)]
        timeout_ms: u32,
    },
    Hud {
        #[serde(default)]
        title: String,
        text: String,
        #[serde(default = "default_hud_ttl")]
        ttl_ms: u32,
        #[serde(default = "default_neg_one")]
        x: i32,
        #[serde(default = "default_neg_one")]
        y: i32,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Response {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub data: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub error: Option<ErrorPayload>,
}

impl Response {
    pub fn ok<T: Serialize>(val: T) -> Self {
        Self {
            ok: true,
            data: Some(serde_json::to_value(val).unwrap_or(serde_json::Value::Null)),
            error: None,
        }
    }

    pub fn err(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            ok: false,
            data: None,
            error: Some(ErrorPayload {
                code,
                message: message.into(),
            }),
        }
    }
}

fn default_true() -> bool {
    true
}
fn default_depth() -> u32 {
    12
}
fn default_max_nodes() -> usize {
    300
}
fn default_max_dim() -> u32 {
    1920
}
fn default_drag_ms() -> u64 {
    200
}
fn default_timeout_ms() -> u64 {
    5000
}
fn default_lease_secs() -> u64 {
    300
}
fn default_sketch_pad() -> i32 {
    48
}
fn default_hud_ttl() -> u32 {
    4500
}
fn default_neg_one() -> i32 {
    -1
}
