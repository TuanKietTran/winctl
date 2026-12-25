use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tungstenite::Message;

use crate::error::{Result, WinCtlError};
use crate::logging::now_ms;
use crate::protocol::{
    ActionResult, CdpTarget, DesktopEvent, ElementInfo, EventKind, MouseButton, Rect, Snapshot,
    WindowInfo,
};

#[derive(Clone)]
pub struct CdpRef {
    pub ws_url: String,
    pub backend_node_id: i64,
    pub info: ElementInfo,
}

#[derive(Default)]
pub struct CdpStore {
    seq: u64,
    next_ref: usize,
    refs: HashMap<String, CdpRef>,
    last_snapshots: HashMap<String, Snapshot>,
}

impl CdpStore {
    pub fn lookup(&self, ref_id: &str) -> Option<&CdpRef> {
        self.refs.get(ref_id)
    }

    pub fn stats(&self) -> (usize, usize) {
        (self.last_snapshots.len(), self.refs.len())
    }
}

pub fn discover_targets(ports: &[u16]) -> Vec<CdpTarget> {
    let scan_ports: &[u16] = if ports.is_empty() {
        &[9222, 9223, 9229, 9333]
    } else {
        ports
    };
    let mut out = Vec::new();
    for &port in scan_ports {
        if let Ok(list) = fetch_json_list(port) {
            for item in list {
                let ws_url = item
                    .get("webSocketDebuggerUrl")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let target_type = item
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                if ws_url.is_empty() {
                    continue;
                }
                out.push(CdpTarget {
                    id: item
                        .get("id")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    target_type,
                    title: item
                        .get("title")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    url: item
                        .get("url")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    ws_url,
                    port,
                });
            }
        }
    }
    out
}

fn fetch_json_list(port: u16) -> Result<Vec<Value>> {
    let addr: SocketAddr = ([127, 0, 0, 1], port).into();
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_millis(120))
        .map_err(|e| WinCtlError::cdp(format!("CDP port {port} unreachable: {e}")))?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(400)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(200)));

    let req = format!(
        "GET /json/list HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(req.as_bytes())?;
    let mut raw = Vec::new();
    let _ = stream.read_to_end(&mut raw);
    let text = String::from_utf8_lossy(&raw);
    let body = text
        .split_once("\r\n\r\n")
        .map(|(_, b)| b)
        .unwrap_or(text.as_ref());
    let parsed: Vec<Value> = serde_json::from_str(body)
        .map_err(|e| WinCtlError::cdp(format!("invalid /json/list JSON: {e}")))?;
    Ok(parsed)
}

pub fn resolve_ws_url(cdp_spec: &str) -> Result<String> {
    let s = cdp_spec.trim();
    if s.starts_with("ws://") || s.starts_with("wss://") {
        return Ok(s.to_string());
    }
    let port = s
        .strip_prefix("http://127.0.0.1:")
        .or_else(|| s.strip_prefix("http://localhost:"))
        .unwrap_or(s)
        .split('/')
        .next()
        .unwrap_or(s)
        .parse::<u16>()
        .map_err(|_| WinCtlError::cdp(format!("invalid CDP spec '{cdp_spec}'; expected port or ws:// URL")))?;

    let targets = discover_targets(&[port]);
    targets
        .into_iter()
        .find(|t| t.target_type == "page")
        .map(|t| t.ws_url)
        .ok_or_else(|| WinCtlError::cdp(format!("no CDP page target found on port {port}")))
}

struct CdpSession {
    socket: tungstenite::WebSocket<tungstenite::stream::MaybeTlsStream<TcpStream>>,
    next_id: u64,
}

impl CdpSession {
    fn connect(ws_url: &str) -> Result<Self> {
        let (socket, _) = tungstenite::connect(ws_url)
            .map_err(|e| WinCtlError::cdp(format!("CDP WebSocket connect failed: {e}")))?;
        Ok(Self { socket, next_id: 1 })
    }

    fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        let id = self.next_id;
        self.next_id += 1;
        let payload = json!({
            "id": id,
            "method": method,
            "params": params,
        });
        self.socket
            .send(Message::Text(payload.to_string()))
            .map_err(|e| WinCtlError::cdp(format!("CDP send {method} failed: {e}")))?;

        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            let msg = self
                .socket
                .read()
                .map_err(|e| WinCtlError::cdp(format!("CDP read failed: {e}")))?;
            if let Message::Text(txt) = msg {
                if let Ok(val) = serde_json::from_str::<Value>(&txt) {
                    if val.get("id").and_then(Value::as_u64) == Some(id) {
                        if let Some(err) = val.get("error") {
                            return Err(WinCtlError::cdp(format!("CDP {method}: {err}")));
                        }
                        return Ok(val.get("result").cloned().unwrap_or(Value::Null));
                    }
                }
            }
        }
        Err(WinCtlError::cdp(format!("CDP {method} timed out")))
    }
}

pub fn cdp_snapshot(
    store: &mut CdpStore,
    cdp_spec: &str,
    interactive: bool,
    max_nodes: usize,
    want_diff: bool,
) -> Result<Snapshot> {
    let start = Instant::now();
    let ws_url = resolve_ws_url(cdp_spec)?;
    let mut sess = CdpSession::connect(&ws_url)?;

    let title = sess
        .call("Runtime.evaluate", json!({ "expression": "document.title", "returnByValue": true }))
        .ok()
        .and_then(|r| r.pointer("/result/value").and_then(Value::as_str).map(String::from))
        .unwrap_or_default();

    let ax = sess.call("Accessibility.getFullAXTree", json!({}))?;
    let nodes = ax
        .get("nodes")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    store.seq += 1;
    let snapshot_id = format!("c{}", store.seq);
    store.refs.retain(|_, v| v.ws_url != ws_url);

    let mut elements = Vec::new();
    let mut truncated = false;
    if store.next_ref == 0 || store.next_ref > 50_000 {
        store.next_ref = 1;
    }

    for node in &nodes {
        if node.get("ignored").and_then(Value::as_bool).unwrap_or(false) {
            continue;
        }
        let role = node
            .pointer("/role/value")
            .and_then(Value::as_str)
            .unwrap_or("generic")
            .to_ascii_lowercase();
        let name = node
            .pointer("/name/value")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let value = node
            .pointer("/value/value")
            .and_then(Value::as_str)
            .map(String::from);
        let backend_node_id = node.get("backendDOMNodeId").and_then(Value::as_i64);

        let is_interactive = matches!(
            role.as_str(),
            "button"
                | "link"
                | "textbox"
                | "searchbox"
                | "checkbox"
                | "radio"
                | "combobox"
                | "menuitem"
                | "tab"
                | "option"
                | "switch"
                | "slider"
        );

        if interactive && !is_interactive {
            continue;
        }
        if !interactive && name.is_empty() && value.is_none() && !is_interactive {
            continue;
        }

        if elements.len() >= max_nodes {
            truncated = true;
            break;
        }

        let id = format!("c{}", store.next_ref);
        store.next_ref += 1;
        let info = ElementInfo {
            id: id.clone(),
            role: role.clone(),
            name,
            automation_id: String::new(),
            value,
            checked: None,
            selected: None,
            enabled: true,
            offscreen: false,
            rect: Rect::default(),
            depth: 1,
            actions: vec!["cdp".to_string()],
            runtime_id: Vec::new(),
            backend_node_id,
        };
        if let Some(bnid) = backend_node_id {
            store.refs.insert(
                id.clone(),
                CdpRef {
                    ws_url: ws_url.clone(),
                    backend_node_id: bnid,
                    info: info.clone(),
                },
            );
        }
        elements.push(info);
    }

    let win = WindowInfo {
        hwnd: 0,
        hwnd_hex: "0x00000000".to_string(),
        pid: 0,
        exe: "cdp".to_string(),
        title,
        class_name: "CDP".to_string(),
        framework: "cdp".to_string(),
        rect: Rect::default(),
        active: true,
        minimized: false,
        elevated: false,
    };

    let diff = if want_diff {
        store
            .last_snapshots
            .get(&ws_url)
            .map(|prev| crate::uia::compute_diff(prev, &elements))
    } else {
        None
    };

    let snap = Snapshot {
        snapshot_id,
        backend: "cdp".to_string(),
        window: win,
        elapsed_ms: start.elapsed().as_millis() as u64,
        total_nodes: nodes.len(),
        truncated,
        elements,
        diff,
    };
    store.last_snapshots.insert(ws_url, snap.clone());
    Ok(snap)
}

pub fn cdp_click_ref(
    store: &CdpStore,
    ref_id: &str,
    button: MouseButton,
    double: bool,
) -> Result<ActionResult> {
    let start = Instant::now();
    let entry = store
        .lookup(ref_id)
        .ok_or_else(|| WinCtlError::stale_ref(format!("unknown CDP ref '{ref_id}'")))?;
    let mut sess = CdpSession::connect(&entry.ws_url)?;
    let box_res = sess.call(
        "DOM.getBoxModel",
        json!({ "backendNodeId": entry.backend_node_id }),
    )?;
    let quad = box_res
        .pointer("/model/content")
        .and_then(Value::as_array)
        .ok_or_else(|| WinCtlError::cdp("element has no layout box"))?;
    if quad.len() < 8 {
        return Err(WinCtlError::cdp("invalid quad from DOM.getBoxModel"));
    }
    let cx = (quad[0].as_f64().unwrap_or(0.0) + quad[4].as_f64().unwrap_or(0.0)) / 2.0;
    let cy = (quad[1].as_f64().unwrap_or(0.0) + quad[5].as_f64().unwrap_or(0.0)) / 2.0;

    let btn = match button {
        MouseButton::Left => "left",
        MouseButton::Right => "right",
        MouseButton::Middle => "middle",
    };
    let count = if double { 2 } else { 1 };
    let _ = sess.call(
        "Input.dispatchMouseEvent",
        json!({ "type": "mouseMoved", "x": cx, "y": cy }),
    );
    sess.call(
        "Input.dispatchMouseEvent",
        json!({ "type": "mousePressed", "x": cx, "y": cy, "button": btn, "clickCount": count }),
    )?;
    sess.call(
        "Input.dispatchMouseEvent",
        json!({ "type": "mouseReleased", "x": cx, "y": cy, "button": btn, "clickCount": count }),
    )?;

    Ok(ActionResult {
        ok: true,
        action: if double { "double_click" } else { "click" }.to_string(),
        tier: "cdp:input".to_string(),
        hwnd: 0,
        target_ref: Some(ref_id.to_string()),
        point: Some((cx.round() as i32, cy.round() as i32)),
        elapsed_ms: start.elapsed().as_millis() as u64,
        note: None,
    })
}

pub fn cdp_type_ref(
    store: &CdpStore,
    ref_id: &str,
    text: &str,
    enter: bool,
) -> Result<ActionResult> {
    let start = Instant::now();
    let entry = store
        .lookup(ref_id)
        .ok_or_else(|| WinCtlError::stale_ref(format!("unknown CDP ref '{ref_id}'")))?;
    let mut sess = CdpSession::connect(&entry.ws_url)?;
    sess.call("DOM.focus", json!({ "backendNodeId": entry.backend_node_id }))?;
    sess.call("Input.insertText", json!({ "text": text }))?;
    if enter {
        sess.call(
            "Input.dispatchKeyEvent",
            json!({ "type": "keyDown", "key": "Enter", "code": "Enter", "windowsVirtualKeyCode": 13 }),
        )?;
        sess.call(
            "Input.dispatchKeyEvent",
            json!({ "type": "keyUp", "key": "Enter", "code": "Enter", "windowsVirtualKeyCode": 13 }),
        )?;
    }
    Ok(ActionResult {
        ok: true,
        action: "type".to_string(),
        tier: "cdp:input".to_string(),
        hwnd: 0,
        target_ref: Some(ref_id.to_string()),
        point: None,
        elapsed_ms: start.elapsed().as_millis() as u64,
        note: None,
    })
}

pub fn cdp_navigate(cdp_spec: &str, url: &str) -> Result<Value> {
    let ws_url = resolve_ws_url(cdp_spec)?;
    let mut sess = CdpSession::connect(&ws_url)?;
    sess.call("Page.enable", json!({}))?;
    sess.call("Page.navigate", json!({ "url": url }))
}

pub fn cdp_eval(cdp_spec: &str, expr: &str) -> Result<Value> {
    let ws_url = resolve_ws_url(cdp_spec)?;
    let mut sess = CdpSession::connect(&ws_url)?;
    sess.call(
        "Runtime.evaluate",
        json!({ "expression": expr, "returnByValue": true, "awaitPromise": true }),
    )
}

pub fn spawn_cdp_event_thread(
    cdp_spec: String,
    stop: Arc<AtomicBool>,
    seq: Arc<std::sync::atomic::AtomicU64>,
    emit: Arc<Mutex<Box<dyn FnMut(DesktopEvent) + Send>>>,
) -> Result<std::thread::JoinHandle<()>> {
    let ws_url = resolve_ws_url(&cdp_spec)?;
    let mut sess = CdpSession::connect(&ws_url)?;
    let _ = sess.call("Page.enable", json!({}));
    let _ = sess.call("DOM.enable", json!({}));
    let _ = sess.call("Runtime.enable", json!({}));

    if let tungstenite::stream::MaybeTlsStream::Plain(ref tcp) = sess.socket.get_ref() {
        let _ = tcp.set_read_timeout(Some(Duration::from_millis(150)));
    }

    let handle = std::thread::Builder::new()
        .name("winctl-cdp-stream".to_string())
        .spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                match sess.socket.read() {
                    Ok(Message::Text(txt)) => {
                        if let Ok(val) = serde_json::from_str::<Value>(&txt) {
                            if let Some(method) = val.get("method").and_then(Value::as_str) {
                                let ev = DesktopEvent {
                                    seq: seq.fetch_add(1, Ordering::Relaxed) + 1,
                                    ts_ms: now_ms(),
                                    kind: EventKind::Cdp,
                                    hwnd: 0,
                                    pid: 0,
                                    tid: 0,
                                    id_object: 0,
                                    id_child: 0,
                                    title: method.to_string(),
                                    exe: "cdp".to_string(),
                                    rect: Rect::default(),
                                    detail: val.get("params").cloned(),
                                };
                                if let Ok(mut f) = emit.lock() {
                                    f(ev);
                                }
                            }
                        }
                    }
                    Ok(Message::Close(_)) => break,
                    Ok(_) => {}
                    Err(tungstenite::Error::Io(ref io_err))
                        if matches!(
                            io_err.kind(),
                            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                        ) => {}
                    Err(_) => break,
                }
            }
        })
        .map_err(|e| WinCtlError::cdp(format!("failed to spawn CDP stream thread: {e}")))?;

    Ok(handle)
}
