use std::collections::HashMap;
use std::sync::mpsc;
use std::thread;
use std::time::Instant;

use windows::core::{BSTR, VARIANT};
use windows::Win32::Foundation::RECT;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::Win32::UI::Accessibility::{
    AutomationElementMode_Full, CUIAutomation, IUIAutomation, IUIAutomationCacheRequest,
    IUIAutomationElement, IUIAutomationExpandCollapsePattern, IUIAutomationInvokePattern,
    IUIAutomationScrollPattern, IUIAutomationSelectionItemPattern, IUIAutomationTogglePattern,
    IUIAutomationValuePattern, ScrollAmount_LargeDecrement, ScrollAmount_LargeIncrement,
    ScrollAmount_NoAmount, ScrollAmount_SmallDecrement, ScrollAmount_SmallIncrement,
    ToggleState_On, TreeScope_Subtree, UIA_AutomationIdPropertyId, UIA_BoundingRectanglePropertyId,
    UIA_ButtonControlTypeId, UIA_CheckBoxControlTypeId, UIA_ComboBoxControlTypeId,
    UIA_ControlTypePropertyId, UIA_DataItemControlTypeId, UIA_DocumentControlTypeId,
    UIA_EditControlTypeId, UIA_ExpandCollapsePatternId, UIA_GroupControlTypeId,
    UIA_HyperlinkControlTypeId, UIA_ImageControlTypeId, UIA_InvokePatternId,
    UIA_IsEnabledPropertyId, UIA_IsExpandCollapsePatternAvailablePropertyId,
    UIA_IsInvokePatternAvailablePropertyId, UIA_IsOffscreenPropertyId,
    UIA_IsScrollPatternAvailablePropertyId, UIA_IsSelectionItemPatternAvailablePropertyId,
    UIA_IsTogglePatternAvailablePropertyId, UIA_IsValuePatternAvailablePropertyId,
    UIA_ListControlTypeId, UIA_ListItemControlTypeId, UIA_MenuBarControlTypeId,
    UIA_MenuControlTypeId, UIA_MenuItemControlTypeId, UIA_NamePropertyId, UIA_PaneControlTypeId,
    UIA_RadioButtonControlTypeId, UIA_ScrollBarControlTypeId, UIA_ScrollPatternId,
    UIA_SelectionItemIsSelectedPropertyId, UIA_SelectionItemPatternId, UIA_SliderControlTypeId,
    UIA_SpinnerControlTypeId, UIA_SplitButtonControlTypeId, UIA_TabControlTypeId,
    UIA_TabItemControlTypeId, UIA_TextControlTypeId, UIA_TogglePatternId,
    UIA_ToggleToggleStatePropertyId, UIA_ToolBarControlTypeId, UIA_TreeControlTypeId,
    UIA_TreeItemControlTypeId, UIA_ValuePatternId, UIA_ValueValuePropertyId,
    UIA_WindowControlTypeId,
};

use crate::error::{ErrorCode, Result, WinCtlError};
use crate::protocol::{
    ActionResult, ElementChange, ElementInfo, Rect, Snapshot, SnapshotDiff, WindowInfo,
};
use crate::win32::{hwnd_from_u64, inspect_window};

#[derive(Clone)]
pub struct CachedRefInfo {
    pub hwnd: u64,
    pub element: ElementInfo,
    pub snapshot_id: String,
}

enum WorkerCmd {
    Ping(mpsc::Sender<Result<u64>>),
    Snapshot {
        win: WindowInfo,
        interactive: bool,
        max_depth: u32,
        max_nodes: usize,
        diff: bool,
        reply: mpsc::Sender<Result<Snapshot>>,
    },
    InvokeRef {
        ref_id: String,
        reply: mpsc::Sender<Result<ActionResult>>,
    },
    SetValueRef {
        ref_id: String,
        text: String,
        reply: mpsc::Sender<Result<ActionResult>>,
    },
    ScrollRef {
        ref_id: String,
        dy: i32,
        reply: mpsc::Sender<Result<ActionResult>>,
    },
    LookupRef {
        ref_id: String,
        reply: mpsc::Sender<Option<CachedRefInfo>>,
    },
    Stats(mpsc::Sender<(usize, usize)>),
    Shutdown,
}

struct LiveRef {
    hwnd: u64,
    snapshot_id: String,
    info: ElementInfo,
    live: IUIAutomationElement,
}

struct WorkerState {
    uia: IUIAutomation,
    cache_req: IUIAutomationCacheRequest,
    init_ms: u64,
    seq: u64,
    next_ref: usize,
    refs: HashMap<String, LiveRef>,
    last_snapshots: HashMap<u64, Snapshot>,
}

pub struct UiaWorker {
    tx: mpsc::Sender<WorkerCmd>,
}

impl UiaWorker {
    pub fn spawn() -> Result<Self> {
        let (tx, rx) = mpsc::channel::<WorkerCmd>();
        let (init_tx, init_rx) = mpsc::channel::<Result<()>>();

        thread::Builder::new()
            .name("winctl-uia-mta".to_string())
            .spawn(move || {
                let start = Instant::now();
                let init_res = unsafe {
                    let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
                    if hr.is_err() {
                        Err(WinCtlError::uia(format!("CoInitializeEx failed: 0x{:08X}", hr.0 as u32)))
                    } else {
                        Self::create_state(start)
                    }
                };

                match init_res {
                    Ok(mut state) => {
                        let _ = init_tx.send(Ok(()));
                        Self::run_loop(&mut state, rx);
                        drop(state);
                        unsafe {
                            CoUninitialize();
                        }
                    }
                    Err(e) => {
                        let _ = init_tx.send(Err(e));
                        unsafe {
                            CoUninitialize();
                        }
                    }
                }
            })
            .map_err(|e| WinCtlError::uia(format!("failed to spawn UIA thread: {e}")))?;

        init_rx
            .recv()
            .map_err(|_| WinCtlError::uia("UIA worker terminated during init"))??;

        Ok(Self { tx })
    }

    unsafe fn create_state(start: Instant) -> Result<WorkerState> {
        let uia: IUIAutomation = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)
            .map_err(|e| WinCtlError::uia(format!("CoCreateInstance(CUIAutomation) failed: {e}")))?;
        let cache_req = build_cache_request(&uia)?;
        Ok(WorkerState {
            uia,
            cache_req,
            init_ms: start.elapsed().as_millis() as u64,
            seq: 0,
            next_ref: 1,
            refs: HashMap::new(),
            last_snapshots: HashMap::new(),
        })
    }

    fn run_loop(state: &mut WorkerState, rx: mpsc::Receiver<WorkerCmd>) {
        while let Ok(cmd) = rx.recv() {
            match cmd {
                WorkerCmd::Ping(reply) => {
                    let _ = reply.send(Ok(state.init_ms));
                }
                WorkerCmd::Snapshot {
                    win,
                    interactive,
                    max_depth,
                    max_nodes,
                    diff,
                    reply,
                } => {
                    let res = unsafe {
                        take_snapshot(state, win, interactive, max_depth, max_nodes, diff)
                    };
                    let _ = reply.send(res);
                }
                WorkerCmd::InvokeRef { ref_id, reply } => {
                    let res = unsafe { invoke_ref(state, &ref_id) };
                    let _ = reply.send(res);
                }
                WorkerCmd::SetValueRef {
                    ref_id,
                    text,
                    reply,
                } => {
                    let res = unsafe { set_value_ref(state, &ref_id, &text) };
                    let _ = reply.send(res);
                }
                WorkerCmd::ScrollRef { ref_id, dy, reply } => {
                    let res = unsafe { scroll_ref(state, &ref_id, dy) };
                    let _ = reply.send(res);
                }
                WorkerCmd::LookupRef { ref_id, reply } => {
                    let res = state.refs.get(&ref_id).map(|r| CachedRefInfo {
                        hwnd: r.hwnd,
                        element: r.info.clone(),
                        snapshot_id: r.snapshot_id.clone(),
                    });
                    let _ = reply.send(res);
                }
                WorkerCmd::Stats(reply) => {
                    let _ = reply.send((state.last_snapshots.len(), state.refs.len()));
                }
                WorkerCmd::Shutdown => break,
            }
        }
    }

    pub fn ping(&self) -> Result<u64> {
        let (tx, rx) = mpsc::channel();
        self.tx
            .send(WorkerCmd::Ping(tx))
            .map_err(|_| WinCtlError::uia("UIA worker channel closed"))?;
        rx.recv()
            .map_err(|_| WinCtlError::uia("UIA worker dropped reply"))?
    }

    pub fn snapshot(
        &self,
        win: WindowInfo,
        interactive: bool,
        max_depth: u32,
        max_nodes: usize,
        diff: bool,
    ) -> Result<Snapshot> {
        let (tx, rx) = mpsc::channel();
        self.tx
            .send(WorkerCmd::Snapshot {
                win,
                interactive,
                max_depth,
                max_nodes,
                diff,
                reply: tx,
            })
            .map_err(|_| WinCtlError::uia("UIA worker channel closed"))?;
        rx.recv()
            .map_err(|_| WinCtlError::uia("UIA worker dropped reply"))?
    }

    pub fn invoke_ref(&self, ref_id: &str) -> Result<ActionResult> {
        let (tx, rx) = mpsc::channel();
        self.tx
            .send(WorkerCmd::InvokeRef {
                ref_id: ref_id.to_string(),
                reply: tx,
            })
            .map_err(|_| WinCtlError::uia("UIA worker channel closed"))?;
        rx.recv()
            .map_err(|_| WinCtlError::uia("UIA worker dropped reply"))?
    }

    pub fn set_value_ref(&self, ref_id: &str, text: &str) -> Result<ActionResult> {
        let (tx, rx) = mpsc::channel();
        self.tx
            .send(WorkerCmd::SetValueRef {
                ref_id: ref_id.to_string(),
                text: text.to_string(),
                reply: tx,
            })
            .map_err(|_| WinCtlError::uia("UIA worker channel closed"))?;
        rx.recv()
            .map_err(|_| WinCtlError::uia("UIA worker dropped reply"))?
    }

    pub fn scroll_ref(&self, ref_id: &str, dy: i32) -> Result<ActionResult> {
        let (tx, rx) = mpsc::channel();
        self.tx
            .send(WorkerCmd::ScrollRef {
                ref_id: ref_id.to_string(),
                dy,
                reply: tx,
            })
            .map_err(|_| WinCtlError::uia("UIA worker channel closed"))?;
        rx.recv()
            .map_err(|_| WinCtlError::uia("UIA worker dropped reply"))?
    }

    pub fn lookup_ref(&self, ref_id: &str) -> Option<CachedRefInfo> {
        let (tx, rx) = mpsc::channel();
        self.tx
            .send(WorkerCmd::LookupRef {
                ref_id: ref_id.to_string(),
                reply: tx,
            })
            .ok()?;
        rx.recv().ok()?
    }

    pub fn stats(&self) -> (usize, usize) {
        let (tx, rx) = mpsc::channel();
        if self.tx.send(WorkerCmd::Stats(tx)).is_err() {
            return (0, 0);
        }
        rx.recv().unwrap_or((0, 0))
    }
}

impl Drop for UiaWorker {
    fn drop(&mut self) {
        let _ = self.tx.send(WorkerCmd::Shutdown);
    }
}

unsafe fn build_cache_request(uia: &IUIAutomation) -> Result<IUIAutomationCacheRequest> {
    let req = uia
        .CreateCacheRequest()
        .map_err(|e| WinCtlError::uia(format!("CreateCacheRequest failed: {e}")))?;
    req.SetTreeScope(TreeScope_Subtree)?;
    let cond = uia.ControlViewCondition()?;
    req.SetTreeFilter(&cond)?;
    req.SetAutomationElementMode(AutomationElementMode_Full)?;

    for prop in [
        UIA_NamePropertyId,
        UIA_ControlTypePropertyId,
        UIA_BoundingRectanglePropertyId,
        UIA_IsEnabledPropertyId,
        UIA_IsOffscreenPropertyId,
        UIA_AutomationIdPropertyId,
        UIA_ValueValuePropertyId,
        UIA_ToggleToggleStatePropertyId,
        UIA_SelectionItemIsSelectedPropertyId,
        UIA_IsInvokePatternAvailablePropertyId,
        UIA_IsValuePatternAvailablePropertyId,
        UIA_IsTogglePatternAvailablePropertyId,
        UIA_IsSelectionItemPatternAvailablePropertyId,
        UIA_IsExpandCollapsePatternAvailablePropertyId,
        UIA_IsScrollPatternAvailablePropertyId,
    ] {
        req.AddProperty(prop)?;
    }
    Ok(req)
}

unsafe fn take_snapshot(
    state: &mut WorkerState,
    win: WindowInfo,
    interactive: bool,
    max_depth: u32,
    max_nodes: usize,
    want_diff: bool,
) -> Result<Snapshot> {
    let start = Instant::now();
    let hwnd = hwnd_from_u64(win.hwnd);
    let fresh_win = inspect_window(hwnd).unwrap_or(win);

    // Single bulk cross-process IPC call fetching the subtree and all properties
    let root = state
        .uia
        .ElementFromHandleBuildCache(hwnd, &state.cache_req)
        .map_err(|e| WinCtlError::uia(format!("ElementFromHandleBuildCache failed: {e}")))?;

    state.seq += 1;
    let snapshot_id = format!("s{}", state.seq);

    // Evict stale refs belonging to this window before recording fresh ones
    state.refs.retain(|_, v| v.hwnd != fresh_win.hwnd);
    if state.refs.len() > 2000 {
        state.refs.clear();
    }

    let mut elements = Vec::new();
    let mut live_entries: Vec<(String, ElementInfo, IUIAutomationElement)> = Vec::new();
    let mut total_nodes = 0usize;
    let mut truncated = false;
    if state.next_ref > 50_000 {
        state.next_ref = 1;
    }

    walk_cached(
        &root,
        0,
        max_depth,
        max_nodes,
        interactive,
        &mut total_nodes,
        &mut truncated,
        &mut state.next_ref,
        &mut elements,
        &mut live_entries,
    );

    for (id, info, live) in live_entries {
        state.refs.insert(
            id,
            LiveRef {
                hwnd: fresh_win.hwnd,
                snapshot_id: snapshot_id.clone(),
                info,
                live,
            },
        );
    }

    let diff = if want_diff {
        state
            .last_snapshots
            .get(&fresh_win.hwnd)
            .map(|prev| compute_diff(prev, &elements))
    } else {
        None
    };

    let snap = Snapshot {
        snapshot_id,
        backend: "uia".to_string(),
        window: fresh_win.clone(),
        elapsed_ms: start.elapsed().as_millis() as u64,
        total_nodes,
        truncated,
        elements,
        diff,
    };

    if state.last_snapshots.len() > 16 {
        state.last_snapshots.clear();
    }
    state.last_snapshots.insert(fresh_win.hwnd, snap.clone());
    Ok(snap)
}

#[allow(clippy::too_many_arguments)]
unsafe fn walk_cached(
    elem: &IUIAutomationElement,
    depth: u32,
    max_depth: u32,
    max_nodes: usize,
    interactive_only: bool,
    total_nodes: &mut usize,
    truncated: &mut bool,
    next_ref: &mut usize,
    out: &mut Vec<ElementInfo>,
    live_entries: &mut Vec<(String, ElementInfo, IUIAutomationElement)>,
) {
    *total_nodes += 1;
    if out.len() >= max_nodes {
        *truncated = true;
        return;
    }

    let ct = elem.CachedControlType().unwrap_or_default();
    let role = control_type_name(ct.0);
    let name = elem
        .CachedName()
        .map(|b| b.to_string())
        .unwrap_or_default()
        .trim()
        .to_string();
    let automation_id = elem
        .CachedAutomationId()
        .map(|b| b.to_string())
        .unwrap_or_default();
    let enabled = elem.CachedIsEnabled().map(|b| b.as_bool()).unwrap_or(true);
    let offscreen = elem
        .CachedIsOffscreen()
        .map(|b| b.as_bool())
        .unwrap_or(false);
    let rect = elem
        .CachedBoundingRectangle()
        .map(|r: RECT| Rect::from_ltrb(r.left, r.top, r.right, r.bottom))
        .unwrap_or_default();

    let can_invoke = cached_bool(elem, UIA_IsInvokePatternAvailablePropertyId);
    let can_value = cached_bool(elem, UIA_IsValuePatternAvailablePropertyId);
    let can_toggle = cached_bool(elem, UIA_IsTogglePatternAvailablePropertyId);
    let can_select = cached_bool(elem, UIA_IsSelectionItemPatternAvailablePropertyId);
    let can_expand = cached_bool(elem, UIA_IsExpandCollapsePatternAvailablePropertyId);
    let can_scroll = cached_bool(elem, UIA_IsScrollPatternAvailablePropertyId);

    let mut actions = Vec::new();
    if can_invoke {
        actions.push("invoke".to_string());
    }
    if can_value {
        actions.push("value".to_string());
    }
    if can_toggle {
        actions.push("toggle".to_string());
    }
    if can_select {
        actions.push("select".to_string());
    }
    if can_expand {
        actions.push("expand".to_string());
    }
    if can_scroll {
        actions.push("scroll".to_string());
    }

    let value = if can_value {
        cached_string(elem, UIA_ValueValuePropertyId)
    } else {
        None
    };
    let checked = if can_toggle {
        cached_i32(elem, UIA_ToggleToggleStatePropertyId).map(|v| v == ToggleState_On.0)
    } else {
        None
    };
    let selected = if can_select {
        Some(cached_bool(elem, UIA_SelectionItemIsSelectedPropertyId))
    } else {
        None
    };

    let is_interactive = !actions.is_empty()
        || matches!(
            role,
            "button"
                | "edit"
                | "checkbox"
                | "radio"
                | "combobox"
                | "link"
                | "menuitem"
                | "tabitem"
                | "listitem"
                | "treeitem"
                | "slider"
                | "spinner"
                | "splitbutton"
                | "document"
        );

    let include = if interactive_only {
        depth > 0 && is_interactive && (!offscreen || !name.is_empty() || value.is_some())
    } else {
        depth > 0 && (!name.is_empty() || is_interactive || value.is_some())
    };

    if include && !rect.is_empty() {
        let id = format!("e{}", *next_ref);
        *next_ref += 1;
        let info = ElementInfo {
            id: id.clone(),
            role: role.to_string(),
            name,
            automation_id,
            value,
            checked,
            selected,
            enabled,
            offscreen,
            rect,
            depth,
            actions,
            runtime_id: Vec::new(),
            backend_node_id: None,
        };
        out.push(info.clone());
        live_entries.push((id, info, elem.clone()));
    }

    if depth >= max_depth {
        return;
    }

    if let Ok(children) = elem.GetCachedChildren() {
        let len = children.Length().unwrap_or(0);
        for i in 0..len {
            if out.len() >= max_nodes {
                *truncated = true;
                break;
            }
            if let Ok(child) = children.GetElement(i) {
                walk_cached(
                    &child,
                    depth + 1,
                    max_depth,
                    max_nodes,
                    interactive_only,
                    total_nodes,
                    truncated,
                    next_ref,
                    out,
                    live_entries,
                );
            }
        }
    }
}

unsafe fn invoke_ref(state: &WorkerState, ref_id: &str) -> Result<ActionResult> {
    let start = Instant::now();
    let entry = state
        .refs
        .get(ref_id)
        .ok_or_else(|| WinCtlError::stale_ref(format!("unknown or stale ref '{ref_id}'")))?;

    if let Ok(pat) = entry
        .live
        .GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId)
    {
        pat.Toggle()
            .map_err(|e| WinCtlError::uia(format!("TogglePattern failed on {ref_id}: {e}")))?;
        return Ok(ActionResult {
            ok: true,
            action: "click".to_string(),
            tier: "uia:toggle".to_string(),
            hwnd: entry.hwnd,
            target_ref: Some(ref_id.to_string()),
            point: Some(entry.info.rect.center()),
            elapsed_ms: start.elapsed().as_millis() as u64,
            note: None,
        });
    }

    if let Ok(pat) = entry
        .live
        .GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)
    {
        pat.Invoke()
            .map_err(|e| WinCtlError::uia(format!("InvokePattern failed on {ref_id}: {e}")))?;
        return Ok(ActionResult {
            ok: true,
            action: "click".to_string(),
            tier: "uia:invoke".to_string(),
            hwnd: entry.hwnd,
            target_ref: Some(ref_id.to_string()),
            point: Some(entry.info.rect.center()),
            elapsed_ms: start.elapsed().as_millis() as u64,
            note: None,
        });
    }

    if let Ok(pat) = entry
        .live
        .GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId)
    {
        pat.Select()
            .map_err(|e| WinCtlError::uia(format!("SelectionItemPattern failed on {ref_id}: {e}")))?;
        return Ok(ActionResult {
            ok: true,
            action: "click".to_string(),
            tier: "uia:select".to_string(),
            hwnd: entry.hwnd,
            target_ref: Some(ref_id.to_string()),
            point: Some(entry.info.rect.center()),
            elapsed_ms: start.elapsed().as_millis() as u64,
            note: None,
        });
    }

    if let Ok(pat) = entry
        .live
        .GetCurrentPatternAs::<IUIAutomationExpandCollapsePattern>(UIA_ExpandCollapsePatternId)
    {
        let _ = pat.Expand();
        return Ok(ActionResult {
            ok: true,
            action: "click".to_string(),
            tier: "uia:expand".to_string(),
            hwnd: entry.hwnd,
            target_ref: Some(ref_id.to_string()),
            point: Some(entry.info.rect.center()),
            elapsed_ms: start.elapsed().as_millis() as u64,
            note: None,
        });
    }

    Err(WinCtlError::new(
        ErrorCode::Unsupported,
        format!("ref '{ref_id}' ({}) has no clickable UIA pattern", entry.info.role),
    ))
}

unsafe fn set_value_ref(state: &WorkerState, ref_id: &str, text: &str) -> Result<ActionResult> {
    let start = Instant::now();
    let entry = state
        .refs
        .get(ref_id)
        .ok_or_else(|| WinCtlError::stale_ref(format!("unknown or stale ref '{ref_id}'")))?;

    if let Ok(pat) = entry
        .live
        .GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
    {
        let bstr = BSTR::from(text);
        pat.SetValue(&bstr)
            .map_err(|e| WinCtlError::uia(format!("ValuePattern::SetValue failed on {ref_id}: {e}")))?;
        return Ok(ActionResult {
            ok: true,
            action: "type".to_string(),
            tier: "uia:value".to_string(),
            hwnd: entry.hwnd,
            target_ref: Some(ref_id.to_string()),
            point: Some(entry.info.rect.center()),
            elapsed_ms: start.elapsed().as_millis() as u64,
            note: None,
        });
    }

    Err(WinCtlError::new(
        ErrorCode::Unsupported,
        format!("ref '{ref_id}' ({}) does not support ValuePattern", entry.info.role),
    ))
}

unsafe fn scroll_ref(state: &WorkerState, ref_id: &str, dy: i32) -> Result<ActionResult> {
    let start = Instant::now();
    let entry = state
        .refs
        .get(ref_id)
        .ok_or_else(|| WinCtlError::stale_ref(format!("unknown or stale ref '{ref_id}'")))?;

    if let Ok(pat) = entry
        .live
        .GetCurrentPatternAs::<IUIAutomationScrollPattern>(UIA_ScrollPatternId)
    {
        let v_amt = if dy > 240 {
            ScrollAmount_LargeDecrement
        } else if dy > 0 {
            ScrollAmount_SmallDecrement
        } else if dy < -240 {
            ScrollAmount_LargeIncrement
        } else if dy < 0 {
            ScrollAmount_SmallIncrement
        } else {
            ScrollAmount_NoAmount
        };
        pat.Scroll(ScrollAmount_NoAmount, v_amt)
            .map_err(|e| WinCtlError::uia(format!("ScrollPattern failed on {ref_id}: {e}")))?;
        return Ok(ActionResult {
            ok: true,
            action: "scroll".to_string(),
            tier: "uia:scroll".to_string(),
            hwnd: entry.hwnd,
            target_ref: Some(ref_id.to_string()),
            point: Some(entry.info.rect.center()),
            elapsed_ms: start.elapsed().as_millis() as u64,
            note: None,
        });
    }

    Err(WinCtlError::new(
        ErrorCode::Unsupported,
        format!("ref '{ref_id}' does not support ScrollPattern"),
    ))
}

unsafe fn cached_bool(
    elem: &IUIAutomationElement,
    prop: windows::Win32::UI::Accessibility::UIA_PROPERTY_ID,
) -> bool {
    elem.GetCachedPropertyValue(prop)
        .ok()
        .and_then(|v: VARIANT| bool::try_from(&v).ok())
        .unwrap_or(false)
}

unsafe fn cached_i32(
    elem: &IUIAutomationElement,
    prop: windows::Win32::UI::Accessibility::UIA_PROPERTY_ID,
) -> Option<i32> {
    elem.GetCachedPropertyValue(prop)
        .ok()
        .and_then(|v: VARIANT| i32::try_from(&v).ok())
}

unsafe fn cached_string(
    elem: &IUIAutomationElement,
    prop: windows::Win32::UI::Accessibility::UIA_PROPERTY_ID,
) -> Option<String> {
    let v: VARIANT = elem.GetCachedPropertyValue(prop).ok()?;
    let s = BSTR::try_from(&v).ok()?.to_string();
    Some(s)
}

pub fn compute_diff(prev: &Snapshot, current: &[ElementInfo]) -> SnapshotDiff {
    let key = |e: &ElementInfo| {
        if !e.automation_id.is_empty() {
            format!("{}|aid:{}", e.role, e.automation_id)
        } else {
            format!("{}|{}|{},{}", e.role, e.name, e.rect.x / 8, e.rect.y / 8)
        }
    };

    let prev_map: HashMap<String, &ElementInfo> =
        prev.elements.iter().map(|e| (key(e), e)).collect();
    let cur_keys: HashMap<String, &ElementInfo> = current.iter().map(|e| (key(e), e)).collect();

    let mut added = Vec::new();
    let mut changed = Vec::new();

    for e in current {
        let k = key(e);
        match prev_map.get(&k) {
            None => added.push(e.clone()),
            Some(old) => {
                if old.value != e.value {
                    changed.push(ElementChange {
                        id: e.id.clone(),
                        role: e.role.clone(),
                        name: e.name.clone(),
                        field: "value".to_string(),
                        before: old.value.clone().unwrap_or_default(),
                        after: e.value.clone().unwrap_or_default(),
                    });
                }
                if old.checked != e.checked {
                    changed.push(ElementChange {
                        id: e.id.clone(),
                        role: e.role.clone(),
                        name: e.name.clone(),
                        field: "checked".to_string(),
                        before: format!("{:?}", old.checked),
                        after: format!("{:?}", e.checked),
                    });
                }
                if old.enabled != e.enabled {
                    changed.push(ElementChange {
                        id: e.id.clone(),
                        role: e.role.clone(),
                        name: e.name.clone(),
                        field: "enabled".to_string(),
                        before: old.enabled.to_string(),
                        after: e.enabled.to_string(),
                    });
                }
            }
        }
    }

    let removed_count = prev_map
        .keys()
        .filter(|k| !cur_keys.contains_key(*k))
        .count();

    SnapshotDiff {
        previous_id: prev.snapshot_id.clone(),
        added,
        changed,
        removed_count,
    }
}

fn control_type_name(id: i32) -> &'static str {
    match id {
        x if x == UIA_ButtonControlTypeId.0 => "button",
        x if x == UIA_CheckBoxControlTypeId.0 => "checkbox",
        x if x == UIA_ComboBoxControlTypeId.0 => "combobox",
        x if x == UIA_EditControlTypeId.0 => "edit",
        x if x == UIA_HyperlinkControlTypeId.0 => "link",
        x if x == UIA_ImageControlTypeId.0 => "image",
        x if x == UIA_ListItemControlTypeId.0 => "listitem",
        x if x == UIA_ListControlTypeId.0 => "list",
        x if x == UIA_MenuControlTypeId.0 => "menu",
        x if x == UIA_MenuBarControlTypeId.0 => "menubar",
        x if x == UIA_MenuItemControlTypeId.0 => "menuitem",
        x if x == UIA_RadioButtonControlTypeId.0 => "radio",
        x if x == UIA_ScrollBarControlTypeId.0 => "scrollbar",
        x if x == UIA_SliderControlTypeId.0 => "slider",
        x if x == UIA_SpinnerControlTypeId.0 => "spinner",
        x if x == UIA_TabControlTypeId.0 => "tab",
        x if x == UIA_TabItemControlTypeId.0 => "tabitem",
        x if x == UIA_TextControlTypeId.0 => "text",
        x if x == UIA_ToolBarControlTypeId.0 => "toolbar",
        x if x == UIA_TreeControlTypeId.0 => "tree",
        x if x == UIA_TreeItemControlTypeId.0 => "treeitem",
        x if x == UIA_GroupControlTypeId.0 => "group",
        x if x == UIA_DocumentControlTypeId.0 => "document",
        x if x == UIA_SplitButtonControlTypeId.0 => "splitbutton",
        x if x == UIA_WindowControlTypeId.0 => "window",
        x if x == UIA_PaneControlTypeId.0 => "pane",
        x if x == UIA_DataItemControlTypeId.0 => "dataitem",
        _ => "control",
    }
}
