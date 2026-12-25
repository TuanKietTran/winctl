use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use serde::{Deserialize, Serialize};

use crate::error::{ErrorCode, Result, WinCtlError};
use crate::logging::now_ms;

pub const REGISTRY_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryKind {
    Service,
    Proxy,
    Tool,
    Cdp,
}

impl EntryKind {
    pub fn parse(s: &str) -> Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "service" | "svc" => Ok(Self::Service),
            "proxy" => Ok(Self::Proxy),
            "tool" | "cmd" => Ok(Self::Tool),
            "cdp" | "browser" => Ok(Self::Cdp),
            _ => Err(WinCtlError::invalid(format!(
                "unknown entry kind '{s}'; expected service, proxy, tool, or cdp"
            ))),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegistryEntry {
    pub name: String,
    pub kind: EntryKind,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub command: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub cwd: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub cdp_port: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub proxy_ref: Option<String>,
    #[serde(default)]
    pub no_proxy: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub requires_elevation: bool,
    #[serde(default)]
    pub enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub description: Option<String>,
    #[serde(default)]
    pub updated_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegistryDocument {
    pub schema_version: u32,
    pub exported_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub default_proxy: Option<String>,
    pub entries: BTreeMap<String, RegistryEntry>,
}

impl Default for RegistryDocument {
    fn default() -> Self {
        Self {
            schema_version: REGISTRY_SCHEMA_VERSION,
            exported_ms: now_ms(),
            default_proxy: None,
            entries: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolRunResult {
    pub name: String,
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    pub elapsed_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportResult {
    pub imported: usize,
    pub total: usize,
    pub mode: String,
}

pub fn config_dir() -> PathBuf {
    if let Ok(custom) = std::env::var("WINCTL_CONFIG_DIR") {
        if !custom.trim().is_empty() {
            return PathBuf::from(custom);
        }
    }
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        return PathBuf::from(local).join("winctl");
    }
    std::env::temp_dir().join("winctl")
}

pub fn registry_path() -> PathBuf {
    config_dir().join("registry.json")
}

pub fn load_registry() -> Result<RegistryDocument> {
    let path = registry_path();
    if !path.exists() {
        return Ok(RegistryDocument::default());
    }
    let raw = fs::read_to_string(&path)?;
    let doc: RegistryDocument = serde_json::from_str(&raw)
        .map_err(|e| WinCtlError::invalid(format!("corrupt registry {}: {e}", path.display())))?;
    Ok(doc)
}

pub fn save_registry(doc: &mut RegistryDocument) -> Result<()> {
    let dir = config_dir();
    fs::create_dir_all(&dir)?;
    doc.schema_version = REGISTRY_SCHEMA_VERSION;
    doc.exported_ms = now_ms();
    let path = registry_path();
    let tmp = dir.join(format!("registry.{}.tmp", std::process::id()));
    let body = serde_json::to_string_pretty(doc)
        .map_err(|e| WinCtlError::new(ErrorCode::Internal, e.to_string()))?;
    fs::write(&tmp, body)?;
    fs::rename(&tmp, &path)?;
    Ok(())
}

pub fn register_entry(mut entry: RegistryEntry) -> Result<RegistryEntry> {
    if entry.name.trim().is_empty() {
        return Err(WinCtlError::invalid("entry name cannot be empty"));
    }
    entry.updated_ms = now_ms();
    let mut doc = load_registry()?;
    doc.entries.insert(entry.name.clone(), entry.clone());
    save_registry(&mut doc)?;
    Ok(entry)
}

pub fn remove_entry(name: &str) -> Result<RegistryEntry> {
    let mut doc = load_registry()?;
    let removed = doc
        .entries
        .remove(name)
        .ok_or_else(|| WinCtlError::not_found(format!("registry entry '{name}' not found")))?;
    if doc.default_proxy.as_deref() == Some(name) {
        doc.default_proxy = None;
    }
    save_registry(&mut doc)?;
    Ok(removed)
}

pub fn get_entry(name: &str) -> Result<RegistryEntry> {
    let doc = load_registry()?;
    doc.entries
        .get(name)
        .cloned()
        .ok_or_else(|| WinCtlError::not_found(format!("registry entry '{name}' not found")))
}

pub fn list_entries(kind: Option<EntryKind>, tag: Option<&str>) -> Result<Vec<RegistryEntry>> {
    let doc = load_registry()?;
    let tag_l = tag.map(|t| t.to_ascii_lowercase());
    Ok(doc
        .entries
        .into_values()
        .filter(|e| kind.map(|k| e.kind == k).unwrap_or(true))
        .filter(|e| {
            tag_l
                .as_ref()
                .map(|t| e.tags.iter().any(|x| x.to_ascii_lowercase() == *t))
                .unwrap_or(true)
        })
        .collect())
}

pub fn set_default_proxy(name: Option<&str>) -> Result<Option<String>> {
    let mut doc = load_registry()?;
    if let Some(n) = name {
        let entry = doc
            .entries
            .get(n)
            .ok_or_else(|| WinCtlError::not_found(format!("proxy '{n}' not registered")))?;
        if entry.kind != EntryKind::Proxy {
            return Err(WinCtlError::invalid(format!(
                "entry '{n}' is {:?}, not proxy",
                entry.kind
            )));
        }
        doc.default_proxy = Some(n.to_string());
    } else {
        doc.default_proxy = None;
    }
    save_registry(&mut doc)?;
    Ok(doc.default_proxy)
}

pub fn registered_cdp_ports() -> Vec<u16> {
    let Ok(doc) = load_registry() else {
        return Vec::new();
    };
    doc.entries
        .values()
        .filter(|e| e.enabled && e.kind == EntryKind::Cdp)
        .filter_map(|e| e.cdp_port)
        .collect()
}

fn is_secret_key(k: &str) -> bool {
    let u = k.to_ascii_uppercase();
    u.contains("TOKEN")
        || u.contains("SECRET")
        || u.contains("PASSWORD")
        || u.contains("API_KEY")
        || u.contains("AUTH")
}

pub fn export_registry(out_path: Option<&Path>, include_secrets: bool) -> Result<RegistryDocument> {
    let mut doc = load_registry()?;
    doc.exported_ms = now_ms();
    if !include_secrets {
        for entry in doc.entries.values_mut() {
            for (k, v) in entry.env.iter_mut() {
                if is_secret_key(k) && !v.is_empty() {
                    *v = "***REDACTED***".to_string();
                }
            }
        }
    }
    if let Some(p) = out_path {
        if let Some(parent) = p.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let body = serde_json::to_string_pretty(&doc)
            .map_err(|e| WinCtlError::new(ErrorCode::Internal, e.to_string()))?;
        fs::write(p, body)?;
    }
    Ok(doc)
}

pub fn import_registry_json(raw: &str, replace: bool) -> Result<ImportResult> {
    let incoming: RegistryDocument = serde_json::from_str(raw)
        .map_err(|e| WinCtlError::invalid(format!("invalid registry import JSON: {e}")))?;
    if incoming.schema_version == 0 || incoming.schema_version > REGISTRY_SCHEMA_VERSION {
        return Err(WinCtlError::invalid(format!(
            "unsupported registry schema_version {}",
            incoming.schema_version
        )));
    }
    let mut doc = if replace {
        RegistryDocument::default()
    } else {
        load_registry()?
    };
    let count = incoming.entries.len();
    for (k, mut v) in incoming.entries {
        v.name = k.clone();
        v.updated_ms = now_ms();
        doc.entries.insert(k, v);
    }
    if incoming.default_proxy.is_some() {
        doc.default_proxy = incoming.default_proxy;
    }
    save_registry(&mut doc)?;
    Ok(ImportResult {
        imported: count,
        total: doc.entries.len(),
        mode: if replace { "replace" } else { "merge" }.to_string(),
    })
}

pub fn run_registered_entry(name: &str, extra_args: &[String]) -> Result<ToolRunResult> {
    let doc = load_registry()?;
    let entry = doc
        .entries
        .get(name)
        .ok_or_else(|| WinCtlError::not_found(format!("registry entry '{name}' not found")))?;
    if !entry.enabled {
        return Err(WinCtlError::invalid(format!("entry '{name}' is disabled")));
    }
    let program = entry
        .command
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| WinCtlError::invalid(format!("entry '{name}' has no command")))?;

    let mut cmd = Command::new(program);
    cmd.args(&entry.args);
    cmd.args(extra_args);
    if let Some(ref cwd) = entry.cwd {
        cmd.current_dir(cwd);
    }

    // Apply linked proxy or default proxy automatically
    let proxy_name = entry.proxy_ref.as_deref().or(doc.default_proxy.as_deref());
    if let Some(pn) = proxy_name {
        if let Some(proxy) = doc.entries.get(pn) {
            if proxy.enabled && proxy.kind == EntryKind::Proxy {
                if let Some(ref url) = proxy.url {
                    cmd.env("HTTP_PROXY", url);
                    cmd.env("HTTPS_PROXY", url);
                    cmd.env("ALL_PROXY", url);
                }
                if !proxy.no_proxy.is_empty() {
                    cmd.env("NO_PROXY", proxy.no_proxy.join(","));
                }
            }
        }
    }

    for (k, v) in &entry.env {
        cmd.env(k, v);
    }

    let start = Instant::now();
    let out = cmd.output()?;
    Ok(ToolRunResult {
        name: name.to_string(),
        exit_code: out.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&out.stdout).to_string(),
        stderr: String::from_utf8_lossy(&out.stderr).to_string(),
        elapsed_ms: start.elapsed().as_millis() as u64,
    })
}
