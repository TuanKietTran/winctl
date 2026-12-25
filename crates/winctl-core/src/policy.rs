use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{ErrorCode, Result, WinCtlError};
use crate::logging::{append_audit, now_ms};
use crate::registry::{config_dir, load_registry};

pub const POLICY_SCHEMA_VERSION: u32 = 1;

const BROWSER_EXES: &[&str] = &[
    "brave",
    "brave.exe",
    "chrome",
    "chrome.exe",
    "msedge",
    "msedge.exe",
    "firefox",
    "firefox.exe",
    "zen",
    "zen.exe",
    "chromium",
    "chromium.exe",
    "vivaldi",
    "vivaldi.exe",
    "opera",
    "opera.exe",
];

const MEDIA_EXTS: &[&str] = &[
    ".mp4", ".mkv", ".webm", ".mov", ".avi", ".gif", ".png", ".jpg", ".jpeg", ".webp", ".bmp",
    ".mp3", ".wav", ".flac",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PolicyConfig {
    pub schema_version: u32,
    pub updated_ms: u64,
    /// Block synthetic HTML/local-file/unregistered-localhost browser wrappers (`--app=file://...`, etc.)
    pub block_synthetic_web_ui: bool,
    /// Block opening local video/image/audio files in browsers; enforce native `winctl open`
    pub enforce_native_media_open: bool,
    /// When true, `launch` only allows OS system apps or executables registered in registry.json
    pub require_registered_launch: bool,
    /// Explicitly blocked executable basenames (case-insensitive)
    #[serde(default)]
    pub denied_programs: Vec<String>,
    /// Allowed URL schemes for `navigate`
    #[serde(default)]
    pub allowed_schemes: Vec<String>,
}

impl Default for PolicyConfig {
    fn default() -> Self {
        Self {
            schema_version: POLICY_SCHEMA_VERSION,
            updated_ms: now_ms(),
            block_synthetic_web_ui: true,
            enforce_native_media_open: true,
            require_registered_launch: false,
            denied_programs: Vec::new(),
            allowed_schemes: vec![
                "https".to_string(),
                "http".to_string(),
                "ms-settings".to_string(),
            ],
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PolicyPatch {
    #[serde(default)]
    pub block_synthetic_web_ui: Option<bool>,
    #[serde(default)]
    pub enforce_native_media_open: Option<bool>,
    #[serde(default)]
    pub require_registered_launch: Option<bool>,
    #[serde(default)]
    pub add_denied_program: Option<String>,
    #[serde(default)]
    pub remove_denied_program: Option<String>,
}

pub fn policy_path() -> PathBuf {
    config_dir().join("policy.json")
}

pub fn load_policy() -> PolicyConfig {
    let path = policy_path();
    if let Ok(raw) = fs::read_to_string(&path) {
        if let Ok(cfg) = serde_json::from_str::<PolicyConfig>(&raw) {
            return cfg;
        }
    }
    PolicyConfig::default()
}

pub fn save_policy(cfg: &mut PolicyConfig) -> Result<()> {
    let dir = config_dir();
    fs::create_dir_all(&dir)?;
    cfg.schema_version = POLICY_SCHEMA_VERSION;
    cfg.updated_ms = now_ms();
    let path = policy_path();
    let tmp = dir.join(format!("policy.{}.tmp", std::process::id()));
    let body = serde_json::to_string_pretty(cfg)
        .map_err(|e| WinCtlError::new(ErrorCode::Internal, e.to_string()))?;
    fs::write(&tmp, body)?;
    fs::rename(&tmp, &path)?;
    Ok(())
}

pub fn apply_patch(patch: PolicyPatch) -> Result<PolicyConfig> {
    let mut cfg = load_policy();
    if let Some(v) = patch.block_synthetic_web_ui {
        cfg.block_synthetic_web_ui = v;
    }
    if let Some(v) = patch.enforce_native_media_open {
        cfg.enforce_native_media_open = v;
    }
    if let Some(v) = patch.require_registered_launch {
        cfg.require_registered_launch = v;
    }
    if let Some(prog) = patch.add_denied_program {
        let p = prog.trim().to_ascii_lowercase();
        if !p.is_empty() && !cfg.denied_programs.iter().any(|x| x.eq_ignore_ascii_case(&p)) {
            cfg.denied_programs.push(p);
        }
    }
    if let Some(prog) = patch.remove_denied_program {
        let p = prog.trim().to_ascii_lowercase();
        cfg.denied_programs.retain(|x| !x.eq_ignore_ascii_case(&p));
    }
    save_policy(&mut cfg)?;
    Ok(cfg)
}

pub fn reset_policy() -> Result<PolicyConfig> {
    let mut cfg = PolicyConfig::default();
    save_policy(&mut cfg)?;
    Ok(cfg)
}

pub fn export_policy(out_path: Option<&Path>) -> Result<PolicyConfig> {
    let cfg = load_policy();
    if let Some(p) = out_path {
        if let Some(parent) = p.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let body = serde_json::to_string_pretty(&cfg)
            .map_err(|e| WinCtlError::new(ErrorCode::Internal, e.to_string()))?;
        fs::write(p, body)?;
    }
    Ok(cfg)
}

pub fn import_policy(raw: &str) -> Result<PolicyConfig> {
    let mut cfg: PolicyConfig = serde_json::from_str(raw)
        .map_err(|e| WinCtlError::invalid(format!("invalid policy JSON: {e}")))?;
    if cfg.schema_version == 0 || cfg.schema_version > POLICY_SCHEMA_VERSION {
        return Err(WinCtlError::invalid(format!(
            "unsupported policy schema_version {}",
            cfg.schema_version
        )));
    }
    save_policy(&mut cfg)?;
    Ok(cfg)
}

fn deny(op: &str, reason: impl Into<String>) -> WinCtlError {
    let msg = reason.into();
    append_audit("policy", "policy_deny", false, 0, Some(op.to_string()), Some(msg.clone()));
    WinCtlError::new(ErrorCode::PolicyDenied, msg)
}

fn exe_basename(program: &str) -> String {
    Path::new(program)
        .file_name()
        .map(|s| s.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_else(|| program.trim().to_ascii_lowercase())
}

fn is_browser_exe(program: &str) -> bool {
    let base = exe_basename(program);
    BROWSER_EXES.iter().any(|b| *b == base)
}

fn looks_like_media_path(s: &str) -> bool {
    let clean = s
        .trim()
        .trim_matches('"')
        .split('?')
        .next()
        .unwrap_or(s)
        .to_ascii_lowercase();
    MEDIA_EXTS.iter().any(|ext| clean.ends_with(ext))
}

fn is_url_registered(url: &str) -> bool {
    let Ok(doc) = load_registry() else {
        return false;
    };
    let u = url.trim().to_ascii_lowercase();
    doc.entries.values().any(|e| {
        e.enabled
            && e.url
                .as_deref()
                .map(|reg| u.starts_with(&reg.trim().to_ascii_lowercase()))
                .unwrap_or(false)
    })
}

fn is_program_registered(program: &str) -> bool {
    let Ok(doc) = load_registry() else {
        return false;
    };
    let base = exe_basename(program);
    doc.entries.values().any(|e| {
        e.enabled
            && e.command
                .as_deref()
                .map(|c| exe_basename(c) == base || c.eq_ignore_ascii_case(program))
                .unwrap_or(false)
    })
}

fn is_synthetic_web_url(url_raw: &str) -> Option<&'static str> {
    let u = url_raw.trim().trim_matches('"').to_ascii_lowercase();
    if u.starts_with("data:text/html") || u.starts_with("data:text/") {
        return Some("data: HTML URI blocked by block_synthetic_web_ui");
    }
    if u.starts_with("file://") && (u.contains(".html") || u.contains(".htm")) {
        return Some("local file:// HTML wrapper blocked by block_synthetic_web_ui");
    }
    if (u.starts_with("http://127.0.0.1") || u.starts_with("http://localhost"))
        && !is_url_registered(&u)
    {
        return Some("unregistered localhost web wrapper blocked by block_synthetic_web_ui (register service in registry.json first)");
    }
    None
}

pub fn enforce_launch(program: &str, args: &[String]) -> Result<()> {
    let cfg = load_policy();
    let base = exe_basename(program);

    if cfg
        .denied_programs
        .iter()
        .any(|d| d.eq_ignore_ascii_case(&base) || d.eq_ignore_ascii_case(program))
    {
        return Err(deny("launch", format!("program '{base}' is denied by policy")));
    }

    if cfg.require_registered_launch && !is_program_registered(program) {
        return Err(deny(
            "launch",
            format!("program '{base}' is not registered in registry.json (require_registered_launch=true)"),
        ));
    }

    if is_browser_exe(program) {
        for arg in args {
            let a = arg.trim();
            let a_l = a.to_ascii_lowercase();
            let extracted_url = a
                .strip_prefix("--app=")
                .or_else(|| a.strip_prefix("--APP="))
                .unwrap_or(a);

            if cfg.enforce_native_media_open && looks_like_media_path(extracted_url) {
                return Err(deny(
                    "launch",
                    format!(
                        "opening media '{extracted_url}' in browser '{base}' is blocked; use 'winctl open' for native Windows app"
                    ),
                ));
            }

            if cfg.block_synthetic_web_ui {
                if let Some(reason) = is_synthetic_web_url(extracted_url) {
                    return Err(deny("launch", format!("{reason}: '{a}'")));
                }
                if a_l.ends_with(".html") || a_l.ends_with(".htm") {
                    return Err(deny(
                        "launch",
                        format!("local HTML file '{a}' in browser '{base}' is blocked by block_synthetic_web_ui"),
                    ));
                }
            }
        }
    }

    Ok(())
}

pub fn enforce_navigate(url: &str) -> Result<()> {
    let cfg = load_policy();
    let u = url.trim();
    let u_l = u.to_ascii_lowercase();

    if cfg.enforce_native_media_open && looks_like_media_path(&u_l) {
        return Err(deny(
            "navigate",
            format!("navigating browser to media '{u}' is blocked; use 'winctl open' for native app"),
        ));
    }

    if cfg.block_synthetic_web_ui {
        if let Some(reason) = is_synthetic_web_url(&u_l) {
            return Err(deny("navigate", format!("{reason}: '{u}'")));
        }
    }

    if !cfg.allowed_schemes.is_empty() {
        let scheme = u_l.split(':').next().unwrap_or("");
        if !cfg
            .allowed_schemes
            .iter()
            .any(|s| s.eq_ignore_ascii_case(scheme))
        {
            return Err(deny(
                "navigate",
                format!("URL scheme '{scheme}' not in allowed_schemes {:?}", cfg.allowed_schemes),
            ));
        }
    }

    Ok(())
}

pub fn enforce_open(target: &str) -> Result<()> {
    let cfg = load_policy();
    let t_l = target.trim().to_ascii_lowercase();
    if cfg.block_synthetic_web_ui {
        if t_l.ends_with(".html")
            || t_l.ends_with(".htm")
            || t_l.starts_with("file://") && (t_l.contains(".html") || t_l.contains(".htm"))
            || t_l.starts_with("data:text/html")
        {
            return Err(deny(
                "open",
                format!("opening local HTML wrapper '{target}' is blocked by block_synthetic_web_ui"),
            ));
        }
    }
    Ok(())
}
