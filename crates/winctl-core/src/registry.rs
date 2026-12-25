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
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub active_handler: Option<String>,
    #[serde(default)]
    pub handler_fallback: Vec<String>,
    pub entries: BTreeMap<String, RegistryEntry>,
}

impl Default for RegistryDocument {
    fn default() -> Self {
        Self {
            schema_version: REGISTRY_SCHEMA_VERSION,
            exported_ms: now_ms(),
            default_proxy: None,
            active_handler: None,
            handler_fallback: Vec::new(),
            entries: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HandlerStatus {
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub active_handler: Option<String>,
    pub fallback_chain: Vec<String>,
    pub resolved_chain: Vec<String>,
    pub available_handlers: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HandlerAttempt {
    pub name: String,
    pub ok: bool,
    pub exit_code: i32,
    pub elapsed_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HandlerDispatchResult {
    pub used_handler: Option<String>,
    pub failover: bool,
    pub output: String,
    pub attempts: Vec<HandlerAttempt>,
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
    let clean = raw.trim_start_matches('\u{FEFF}');
    let doc: RegistryDocument = serde_json::from_str(clean)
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
    if doc.active_handler.as_deref() == Some(name) {
        doc.active_handler = None;
    }
    doc.handler_fallback.retain(|n| n != name);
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
    if incoming.active_handler.is_some() {
        doc.active_handler = incoming.active_handler;
    }
    if !incoming.handler_fallback.is_empty() {
        doc.handler_fallback = incoming.handler_fallback;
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

fn is_runnable_handler(entry: &RegistryEntry) -> bool {
    entry.enabled
        && matches!(entry.kind, EntryKind::Tool | EntryKind::Service)
        && entry
            .command
            .as_deref()
            .map(|c| !c.trim().is_empty())
            .unwrap_or(false)
}

pub fn available_handler_names(doc: &RegistryDocument) -> Vec<String> {
    let mut tagged: Vec<String> = Vec::new();
    let mut others: Vec<String> = Vec::new();
    for (name, e) in &doc.entries {
        if !is_runnable_handler(e) {
            continue;
        }
        if e.tags.iter().any(|t| t.eq_ignore_ascii_case("handler")) {
            tagged.push(name.clone());
        } else {
            others.push(name.clone());
        }
    }
    tagged.extend(others);
    tagged
}

pub fn resolve_handler_chain_in(doc: &RegistryDocument, explicit: Option<&str>) -> Vec<String> {
    if let Some(ex) = explicit {
        let ex_t = ex.trim();
        if ex_t.eq_ignore_ascii_case("none") || ex_t.eq_ignore_ascii_case("off") {
            return Vec::new();
        }
    } else if let Some(ref act) = doc.active_handler {
        if act.eq_ignore_ascii_case("none") || act.eq_ignore_ascii_case("off") {
            return Vec::new();
        }
    }

    let mut chain: Vec<String> = Vec::new();
    let push_if_valid = |chain: &mut Vec<String>, name: &str| {
        if chain.iter().any(|x| x == name) {
            return;
        }
        if let Some(e) = doc.entries.get(name) {
            if is_runnable_handler(e) {
                chain.push(name.to_string());
            }
        }
    };

    if let Some(ex) = explicit {
        let ex_t = ex.trim();
        if !ex_t.is_empty() && !ex_t.eq_ignore_ascii_case("auto") {
            push_if_valid(&mut chain, ex_t);
        }
    } else if let Some(ref act) = doc.active_handler {
        if !act.trim().is_empty() && !act.eq_ignore_ascii_case("auto") {
            push_if_valid(&mut chain, act.trim());
        }
    }

    for fb in &doc.handler_fallback {
        push_if_valid(&mut chain, fb.trim());
    }

    if chain.is_empty() {
        for (name, e) in &doc.entries {
            if is_runnable_handler(e) && e.tags.iter().any(|t| t.eq_ignore_ascii_case("handler")) {
                push_if_valid(&mut chain, name);
            }
        }
    }

    chain
}

pub fn resolve_handler_chain(explicit: Option<&str>) -> Result<Vec<String>> {
    let doc = load_registry()?;
    Ok(resolve_handler_chain_in(&doc, explicit))
}

pub fn handler_status() -> Result<HandlerStatus> {
    let doc = load_registry()?;
    let resolved_chain = resolve_handler_chain_in(&doc, None);
    let available_handlers = available_handler_names(&doc);
    Ok(HandlerStatus {
        active_handler: doc.active_handler,
        fallback_chain: doc.handler_fallback,
        resolved_chain,
        available_handlers,
    })
}

pub fn set_active_handler(name: Option<&str>) -> Result<HandlerStatus> {
    let mut doc = load_registry()?;
    match name.map(|s| s.trim()) {
        None | Some("") | Some("auto") | Some("AUTO") => {
            doc.active_handler = None;
        }
        Some(n) if n.eq_ignore_ascii_case("none") || n.eq_ignore_ascii_case("off") => {
            doc.active_handler = Some("none".to_string());
        }
        Some(n) => {
            let entry = doc
                .entries
                .get(n)
                .ok_or_else(|| WinCtlError::not_found(format!("handler '{n}' is not registered")))?;
            if !is_runnable_handler(entry) {
                return Err(WinCtlError::invalid(format!(
                    "entry '{n}' is not an enabled tool/service with a command"
                )));
            }
            doc.active_handler = Some(n.to_string());
        }
    }
    save_registry(&mut doc)?;
    handler_status()
}

pub fn set_handler_fallback(chain: Vec<String>) -> Result<HandlerStatus> {
    let mut doc = load_registry()?;
    let mut cleaned = Vec::new();
    for raw in chain {
        let name = raw.trim();
        if name.is_empty() {
            continue;
        }
        let entry = doc
            .entries
            .get(name)
            .ok_or_else(|| WinCtlError::not_found(format!("fallback handler '{name}' is not registered")))?;
        if !matches!(entry.kind, EntryKind::Tool | EntryKind::Service) {
            return Err(WinCtlError::invalid(format!(
                "fallback entry '{name}' must be a tool or service"
            )));
        }
        if !cleaned.iter().any(|x| x == name) {
            cleaned.push(name.to_string());
        }
    }
    doc.handler_fallback = cleaned;
    save_registry(&mut doc)?;
    handler_status()
}

pub fn dispatch_handler_chain(
    explicit: Option<&str>,
    prompt_text: &str,
    attachment: Option<&str>,
    prev_title: &str,
    prev_exe: &str,
    stdin_json: &str,
) -> Result<HandlerDispatchResult> {
    use std::io::Write;
    use std::process::Stdio;

    let doc = load_registry()?;
    let chain = resolve_handler_chain_in(&doc, explicit);
    if chain.is_empty() {
        // If user explicitly named a nonexistent handler, report not_found instead of silent no-op
        if let Some(ex) = explicit {
            let ex_t = ex.trim();
            if !ex_t.is_empty()
                && !ex_t.eq_ignore_ascii_case("auto")
                && !ex_t.eq_ignore_ascii_case("none")
                && !ex_t.eq_ignore_ascii_case("off")
            {
                return Err(WinCtlError::not_found(format!(
                    "registered handler '{ex_t}' not found or disabled"
                )));
            }
        }
        return Ok(HandlerDispatchResult {
            used_handler: None,
            failover: false,
            output: String::new(),
            attempts: Vec::new(),
        });
    }

    let att = attachment.unwrap_or("");
    let mut attempts = Vec::with_capacity(chain.len());

    for (idx, name) in chain.iter().enumerate() {
        let Some(entry) = doc.entries.get(name) else {
            continue;
        };
        let Some(program) = entry.command.as_deref().filter(|s| !s.trim().is_empty()) else {
            attempts.push(HandlerAttempt {
                name: name.clone(),
                ok: false,
                exit_code: -1,
                elapsed_ms: 0,
                error: Some("missing command".to_string()),
            });
            continue;
        };

        let uses_prompt_template = entry.args.iter().any(|a| a.contains("{prompt}"));
        let expanded_args: Vec<String> = entry
            .args
            .iter()
            .map(|a| {
                a.replace("{prompt}", prompt_text)
                    .replace("{attachment}", att)
                    .replace("{prev_title}", prev_title)
                    .replace("{prev_exe}", prev_exe)
            })
            .collect();

        let mut cmd = Command::new(program);
        cmd.args(&expanded_args)
            .stdin(if uses_prompt_template {
                Stdio::null()
            } else {
                Stdio::piped()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(ref cwd) = entry.cwd {
            cmd.current_dir(cwd);
        }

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

        cmd.env("WINCTL_PROMPT", prompt_text);
        cmd.env("WINCTL_ATTACHMENT", att);
        cmd.env("WINCTL_PREV_TITLE", prev_title);
        cmd.env("WINCTL_PREV_EXE", prev_exe);
        if let Ok(exe_path) = std::env::current_exe() {
            cmd.env("WINCTL_EXE", &exe_path);
            if let Some(exe_dir) = exe_path.parent() {
                let cur_path = std::env::var_os("PATH").unwrap_or_default();
                let mut paths = vec![exe_dir.to_path_buf()];
                paths.extend(std::env::split_paths(&cur_path));
                if let Ok(joined) = std::env::join_paths(paths) {
                    cmd.env("PATH", joined);
                }
            }
        }
        for (k, v) in &entry.env {
            cmd.env(k, v);
        }

        let start = Instant::now();
        match cmd.spawn() {
            Ok(mut child) => {
                if let Some(mut stdin) = child.stdin.take() {
                    let _ = writeln!(stdin, "{stdin_json}");
                }
                match child.wait_with_output() {
                    Ok(out) => {
                        let elapsed_ms = start.elapsed().as_millis() as u64;
                        let code = out.status.code().unwrap_or(-1);
                        let stdout_s = String::from_utf8_lossy(&out.stdout).trim().to_string();
                        let stderr_s = String::from_utf8_lossy(&out.stderr).trim().to_string();
                        if out.status.success() && (!stdout_s.is_empty() || !stderr_s.is_empty()) {
                            let reply = if !stdout_s.is_empty() { stdout_s } else { stderr_s };
                            attempts.push(HandlerAttempt {
                                name: name.clone(),
                                ok: true,
                                exit_code: code,
                                elapsed_ms,
                                error: None,
                            });
                            return Ok(HandlerDispatchResult {
                                used_handler: Some(name.clone()),
                                failover: idx > 0,
                                output: reply,
                                attempts,
                            });
                        } else {
                            let err_msg = if !stderr_s.is_empty() {
                                stderr_s
                            } else if !out.status.success() {
                                format!("exit code {code}")
                            } else {
                                "empty output".to_string()
                            };
                            attempts.push(HandlerAttempt {
                                name: name.clone(),
                                ok: false,
                                exit_code: code,
                                elapsed_ms,
                                error: Some(err_msg),
                            });
                        }
                    }
                    Err(e) => {
                        attempts.push(HandlerAttempt {
                            name: name.clone(),
                            ok: false,
                            exit_code: -1,
                            elapsed_ms: start.elapsed().as_millis() as u64,
                            error: Some(e.to_string()),
                        });
                    }
                }
            }
            Err(e) => {
                attempts.push(HandlerAttempt {
                    name: name.clone(),
                    ok: false,
                    exit_code: -1,
                    elapsed_ms: start.elapsed().as_millis() as u64,
                    error: Some(e.to_string()),
                });
            }
        }
    }

    Ok(HandlerDispatchResult {
        used_handler: None,
        failover: attempts.len() > 1,
        output: String::new(),
        attempts,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dynamic_handler_switch_and_failover() {
        let tmp = std::env::temp_dir().join(format!("winctl_reg_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        std::env::set_var("WINCTL_CONFIG_DIR", &tmp);

        // Register a failing primary and a working backup (purely dynamic, zero hardcoding)
        register_entry(RegistryEntry {
            name: "primary_fail".into(),
            kind: EntryKind::Tool,
            command: Some("cmd".into()),
            args: vec!["/C".into(), "exit 7".into()],
            cwd: None,
            url: None,
            cdp_port: None,
            proxy_ref: None,
            no_proxy: vec![],
            env: BTreeMap::new(),
            tags: vec!["handler".into()],
            requires_elevation: false,
            enabled: true,
            description: Some("simulated failing primary".into()),
            updated_ms: 0,
        })
        .unwrap();

        register_entry(RegistryEntry {
            name: "backup_ok".into(),
            kind: EntryKind::Tool,
            command: Some("cmd".into()),
            args: vec!["/C".into(), "echo reply:{prompt}".into()],
            cwd: None,
            url: None,
            cdp_port: None,
            proxy_ref: None,
            no_proxy: vec![],
            env: BTreeMap::new(),
            tags: vec!["handler".into()],
            requires_elevation: false,
            enabled: true,
            description: Some("simulated healthy backup".into()),
            updated_ms: 0,
        })
        .unwrap();

        set_active_handler(Some("primary_fail")).unwrap();
        set_handler_fallback(vec!["primary_fail".into(), "backup_ok".into()]).unwrap();

        let st = handler_status().unwrap();
        assert_eq!(st.active_handler.as_deref(), Some("primary_fail"));
        assert_eq!(st.resolved_chain, vec!["primary_fail", "backup_ok"]);

        let res = dispatch_handler_chain(None, "hello_mambo", None, "Desktop", "explorer.exe", "{}").unwrap();
        assert_eq!(res.used_handler.as_deref(), Some("backup_ok"));
        assert!(res.failover);
        assert_eq!(res.attempts.len(), 2);
        assert!(!res.attempts[0].ok);
        assert!(res.attempts[1].ok);
        assert!(res.output.contains("reply:hello_mambo"));

        // Dynamic switch to backup_ok directly -> no failover needed
        set_active_handler(Some("backup_ok")).unwrap();
        let res2 = dispatch_handler_chain(None, "direct", None, "", "", "{}").unwrap();
        assert_eq!(res2.used_handler.as_deref(), Some("backup_ok"));
        assert!(!res2.failover);
        assert_eq!(res2.attempts.len(), 1);

        // Dynamic disable ("none") -> empty chain
        set_active_handler(Some("none")).unwrap();
        let res3 = dispatch_handler_chain(None, "local_only", None, "", "", "{}").unwrap();
        assert_eq!(res3.used_handler, None);
        assert!(res3.attempts.is_empty());

        let _ = fs::remove_dir_all(&tmp);
        std::env::remove_var("WINCTL_CONFIG_DIR");
    }
}
