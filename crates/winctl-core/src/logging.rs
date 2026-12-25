use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tracing_subscriber::EnvFilter;

use crate::error::Result;

pub fn log_dir() -> PathBuf {
    if let Ok(custom) = std::env::var("WINCTL_LOG_DIR") {
        if !custom.trim().is_empty() {
            return PathBuf::from(custom);
        }
    }
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        return PathBuf::from(local).join("winctl").join("logs");
    }
    std::env::temp_dir().join("winctl").join("logs")
}

pub fn log_file_path() -> PathBuf {
    log_dir().join("winctl.jsonl")
}

pub fn init_tracing(verbose: bool) {
    let default_level = if verbose { "debug" } else { "warn" };
    let filter = EnvFilter::try_from_env("WINCTL_LOG")
        .unwrap_or_else(|_| EnvFilter::new(default_level));

    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .with_target(false)
        .compact()
        .try_init();
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditRecord {
    pub ts_ms: u64,
    pub pid: u32,
    pub role: String,
    pub level: String,
    pub op: String,
    pub ok: bool,
    pub elapsed_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub error: Option<String>,
}

static FILE_LOCK: Mutex<()> = Mutex::new(());

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn append_audit(
    role: &str,
    op: &str,
    ok: bool,
    elapsed_ms: u64,
    detail: Option<String>,
    error: Option<String>,
) {
    let dir = log_dir();
    let _ = fs::create_dir_all(&dir);
    let path = dir.join("winctl.jsonl");

    let rec = AuditRecord {
        ts_ms: now_ms(),
        pid: std::process::id(),
        role: role.to_string(),
        level: if ok { "info".to_string() } else { "error".to_string() },
        op: op.to_string(),
        ok,
        elapsed_ms,
        detail,
        error,
    };

    if let Ok(line) = serde_json::to_string(&rec) {
        if let Ok(_guard) = FILE_LOCK.lock() {
            if let Ok(meta) = fs::metadata(&path) {
                if meta.len() > 5 * 1024 * 1024 {
                    let rotated = dir.join("winctl.prev.jsonl");
                    let _ = fs::remove_file(&rotated);
                    let _ = fs::rename(&path, &rotated);
                }
            }
            if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&path) {
                let _ = writeln!(f, "{line}");
            }
        }
    }
}

pub fn read_tail(limit: usize, level_filter: Option<&str>) -> Result<Vec<AuditRecord>> {
    let path = log_file_path();
    if !path.exists() {
        return Ok(Vec::new());
    }
    let file = fs::File::open(path)?;
    let reader = BufReader::new(file);
    let mut records = Vec::new();
    for line in reader.lines().map_while(std::result::Result::ok) {
        if line.trim().is_empty() {
            continue;
        }
        if let Ok(rec) = serde_json::from_str::<AuditRecord>(&line) {
            if let Some(lvl) = level_filter {
                if !rec.level.eq_ignore_ascii_case(lvl) {
                    continue;
                }
            }
            records.push(rec);
        }
    }
    if records.len() > limit {
        Ok(records.split_off(records.len() - limit))
    } else {
        Ok(records)
    }
}
