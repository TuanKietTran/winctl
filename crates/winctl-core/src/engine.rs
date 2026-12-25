use std::sync::mpsc;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::json;

use crate::auth::AuthGuard;
use crate::capture::capture_and_save;
use crate::cdp::{
    CdpStore, cdp_click_ref, cdp_eval, cdp_navigate, cdp_snapshot, cdp_type_ref, discover_targets,
};
use crate::error::{ErrorCode, Result, WinCtlError};
use crate::events::{EventStreamHandle, probe_winevent_health};
use crate::hardware;
use crate::input::{
    background_click, background_scroll, foreground_click, foreground_drag, foreground_key_chord,
    foreground_scroll, foreground_type_unicode,
};
use crate::logging::{append_audit, log_file_path};
use crate::overlay;
use crate::policy;
use crate::protocol::{
    ActionResult, BatchResult, BatchStepResult, DoctorReport, EventKind, InputMode, MouseButton,
    Request, Response, Snapshot, WaitResult, WatchOptions, WindowTarget,
};
use crate::registry;
use crate::uia::UiaWorker;
use crate::win32::{
    check_elevation_compat, close_window, current_process_elevated, focus_window,
    init_dpi_awareness, launch_program, list_windows, open_native, resolve_target,
    set_window_bounds, set_window_state, virtual_screen_rect,
};

pub const ABI_VERSION: u32 = 1;

pub struct Engine {
    uia: UiaWorker,
    cdp: Mutex<CdpStore>,
    auth: AuthGuard,
    dpi_aware: bool,
    role: String,
}

impl Engine {
    pub fn new(role: impl Into<String>) -> Result<Self> {
        let dpi_aware = init_dpi_awareness();
        let uia = UiaWorker::spawn()?;
        Ok(Self {
            uia,
            cdp: Mutex::new(CdpStore::default()),
            auth: AuthGuard::new(),
            dpi_aware,
            role: role.into(),
        })
    }

    pub fn cache_stats(&self) -> (usize, usize) {
        let (us, ur) = self.uia.stats();
        let (cs, cr) = self.cdp.lock().map(|c| c.stats()).unwrap_or((0, 0));
        (us + cs, ur + cr)
    }

    pub fn doctor(&self, daemon_running: bool) -> DoctorReport {
        let (uia_ok, uia_init_ms) = match self.uia.ping() {
            Ok(ms) => (true, ms),
            Err(_) => (false, 0),
        };
        let winevent_ok = probe_winevent_health();
        let visible_windows = list_windows(false).len();
        let cdp_targets = discover_targets(&[]).len();
        DoctorReport {
            ok: uia_ok && winevent_ok,
            version: env!("CARGO_PKG_VERSION").to_string(),
            abi_version: ABI_VERSION,
            pid: std::process::id(),
            elevated: current_process_elevated(),
            dpi_aware: self.dpi_aware,
            virtual_screen: virtual_screen_rect(),
            uia_ok,
            uia_init_ms,
            winevent_ok,
            visible_windows,
            cdp_targets,
            daemon_running,
            log_file: log_file_path().to_string_lossy().to_string(),
        }
    }

    pub fn start_watch<F>(&self, opts: WatchOptions, callback: F) -> Result<EventStreamHandle>
    where
        F: FnMut(crate::protocol::DesktopEvent) + Send + 'static,
    {
        EventStreamHandle::start(opts, callback)
    }

    pub fn execute(&self, req: Request) -> Response {
        let op = request_op_name(&req);
        let start = Instant::now();
        let res = self.dispatch(req);
        let elapsed = start.elapsed().as_millis() as u64;

        match res {
            Ok(val) => {
                append_audit(&self.role, op, true, elapsed, None, None);
                Response {
                    ok: true,
                    data: Some(val),
                    error: None,
                }
            }
            Err(e) => {
                append_audit(&self.role, op, false, elapsed, None, Some(e.to_string()));
                Response::err(e.code, e.message)
            }
        }
    }

    fn dispatch(&self, req: Request) -> Result<serde_json::Value> {
        match req {
            Request::Ping => Ok(json!({ "pong": true, "pid": std::process::id() })),
            Request::Status => {
                let (snaps, refs) = self.cache_stats();
                Ok(json!({
                    "pid": std::process::id(),
                    "cached_snapshots": snaps,
                    "cached_refs": refs,
                }))
            }
            Request::Shutdown => Ok(json!({ "shutdown": true })),
            Request::Windows { all } => Ok(serde_json::to_value(list_windows(all)).unwrap()),
            Request::CdpTargets { ports } => {
                let effective = if ports.is_empty() {
                    registry::registered_cdp_ports()
                } else {
                    ports
                };
                Ok(serde_json::to_value(discover_targets(&effective)).unwrap())
            }
            Request::Focus { target } => Ok(serde_json::to_value(focus_window(&target)?).unwrap()),
            Request::Close { target } => Ok(serde_json::to_value(close_window(&target)?).unwrap()),
            Request::WindowState { target, state } => {
                Ok(serde_json::to_value(set_window_state(&target, &state)?).unwrap())
            }
            Request::WindowBounds { target, x, y, w, h } => {
                Ok(serde_json::to_value(set_window_bounds(&target, x, y, w, h)?).unwrap())
            }
            Request::Open { target } => {
                policy::enforce_open(&target)?;
                open_native(&target)?;
                Ok(json!({ "opened": target }))
            }
            Request::Launch {
                program,
                args,
                wait_ms,
            } => {
                policy::enforce_launch(&program, &args)?;
                Ok(serde_json::to_value(launch_program(&program, &args, wait_ms)?).unwrap())
            }
            Request::Snapshot {
                target,
                interactive,
                max_depth,
                max_nodes,
                diff,
            } => {
                let snap = self.do_snapshot(&target, interactive, max_depth, max_nodes, diff)?;
                Ok(serde_json::to_value(snap).unwrap())
            }
            Request::Click {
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
                let res =
                    self.do_click(ref_id, x, y, &target, mode, button, double, focus, force)?;
                Ok(serde_json::to_value(res).unwrap())
            }
            Request::Type {
                ref_id,
                text,
                target,
                mode,
                clear,
                enter,
                focus,
                force,
            } => {
                let res = self.do_type(ref_id, &text, &target, mode, clear, enter, focus, force)?;
                Ok(serde_json::to_value(res).unwrap())
            }
            Request::Key {
                chord,
                target,
                focus,
                force,
            } => {
                let win = resolve_target(&target)?;
                check_elevation_compat(&win)?;
                if focus {
                    let _ = focus_window(&WindowTarget {
                        hwnd: Some(win.hwnd),
                        ..Default::default()
                    });
                    std::thread::sleep(Duration::from_millis(30));
                }
                let res = foreground_key_chord(win.hwnd, &chord, force)?;
                Ok(serde_json::to_value(res).unwrap())
            }
            Request::Scroll {
                ref_id,
                x,
                y,
                dy,
                target,
                mode,
                focus,
                force,
            } => {
                let res = self.do_scroll(ref_id, x, y, dy, &target, mode, focus, force)?;
                Ok(serde_json::to_value(res).unwrap())
            }
            Request::Drag {
                from_x,
                from_y,
                to_x,
                to_y,
                duration_ms,
                target,
                focus,
                force,
            } => {
                let win = resolve_target(&target)?;
                check_elevation_compat(&win)?;
                if focus {
                    let _ = focus_window(&WindowTarget {
                        hwnd: Some(win.hwnd),
                        ..Default::default()
                    });
                    std::thread::sleep(Duration::from_millis(30));
                }
                let res =
                    foreground_drag(win.hwnd, from_x, from_y, to_x, to_y, duration_ms, force)?;
                Ok(serde_json::to_value(res).unwrap())
            }
            Request::Navigate { url, cdp } => {
                policy::enforce_navigate(&url)?;
                cdp_navigate(&cdp, &url)
            }
            Request::Eval { expr, cdp } => cdp_eval(&cdp, &expr),
            Request::Shot {
                target,
                out,
                screen,
                max_dim,
                som,
            } => {
                let res = self.do_shot(&target, &out, screen, max_dim, som)?;
                Ok(serde_json::to_value(res).unwrap())
            }
            Request::Wait {
                target,
                text,
                gone,
                title,
                ms,
                timeout_ms,
            } => {
                let res = self.do_wait(&target, text, gone, title, ms, timeout_ms)?;
                Ok(serde_json::to_value(res).unwrap())
            }
            Request::Watch { .. } => Err(WinCtlError::new(
                ErrorCode::Unsupported,
                "watch is a streaming op; use streaming transport or winctl_watch_start",
            )),
            Request::Batch {
                steps,
                continue_on_error,
            } => {
                let res = self.do_batch(steps, continue_on_error);
                Ok(serde_json::to_value(res).unwrap())
            }
            /* --- Native Hardware / Firmware --- */
            Request::AudioList { capture } => {
                Ok(serde_json::to_value(hardware::audio_list(capture)?).unwrap())
            }
            Request::AudioVolume {
                level,
                device,
                capture,
            } => Ok(
                serde_json::to_value(hardware::audio_set_volume(level, device.as_deref(), capture)?)
                    .unwrap(),
            ),
            Request::AudioMute {
                mode,
                device,
                capture,
            } => Ok(
                serde_json::to_value(hardware::audio_set_mute(&mode, device.as_deref(), capture)?)
                    .unwrap(),
            ),
            Request::DisplayList => Ok(serde_json::to_value(hardware::display_list()).unwrap()),
            Request::DisplayBrightness {
                index,
                level,
                method,
            } => Ok(serde_json::to_value(hardware::display_set_brightness(
                index, level, &method,
            )?)
            .unwrap()),
            Request::DisplayVcpGet { index, code } => {
                Ok(serde_json::to_value(hardware::display_vcp_get(index, code)?).unwrap())
            }
            Request::DisplayVcpSet {
                index,
                code,
                value,
                passkey,
            } => {
                self.auth
                    .require_authorized("display_vcp_set", passkey.as_deref())?;
                Ok(serde_json::to_value(hardware::display_vcp_set(index, code, value)?).unwrap())
            }
            Request::WifiStatus => Ok(serde_json::to_value(hardware::wifi_status()).unwrap()),
            Request::WifiNetworks { scan } => {
                Ok(serde_json::to_value(hardware::wifi_networks(scan)).unwrap())
            }
            Request::WifiConnect { profile, passkey } => {
                self.auth
                    .require_authorized("wifi_connect", passkey.as_deref())?;
                hardware::wifi_connect(&profile)?;
                Ok(json!({ "connected": profile }))
            }
            Request::WifiDisconnect { passkey } => {
                self.auth
                    .require_authorized("wifi_disconnect", passkey.as_deref())?;
                hardware::wifi_disconnect()?;
                Ok(json!({ "disconnected": true }))
            }
            Request::WifiRadio { enable, passkey } => {
                self.auth
                    .require_authorized("wifi_radio", passkey.as_deref())?;
                hardware::wifi_set_radio(enable)?;
                Ok(json!({ "radio_on": enable }))
            }
            Request::NetList { loopback } => {
                Ok(serde_json::to_value(hardware::net_list(loopback)).unwrap())
            }
            Request::NetSetState {
                adapter,
                enable,
                passkey,
            } => {
                self.auth
                    .require_authorized("net_set_state", passkey.as_deref())?;
                let matched = hardware::net_set_state(&adapter, enable)?;
                Ok(json!({ "adapter": matched, "enabled": enable }))
            }
            /* --- Registry --- */
            Request::RegistryAdd { entry } => {
                Ok(serde_json::to_value(registry::register_entry(entry)?).unwrap())
            }
            Request::RegistryRemove { name } => {
                Ok(serde_json::to_value(registry::remove_entry(&name)?).unwrap())
            }
            Request::RegistryGet { name } => {
                Ok(serde_json::to_value(registry::get_entry(&name)?).unwrap())
            }
            Request::RegistryList { kind, tag } => {
                Ok(serde_json::to_value(registry::list_entries(kind, tag.as_deref())?).unwrap())
            }
            Request::RegistryDefaultProxy { name } => {
                let cur = registry::set_default_proxy(name.as_deref())?;
                Ok(json!({ "default_proxy": cur }))
            }
            Request::RegistryHandlerStatus => {
                Ok(serde_json::to_value(registry::handler_status()?).unwrap())
            }
            Request::RegistryHandlerSet { name } => {
                Ok(serde_json::to_value(registry::set_active_handler(name.as_deref())?).unwrap())
            }
            Request::RegistryHandlerFallback { chain } => {
                Ok(serde_json::to_value(registry::set_handler_fallback(chain)?).unwrap())
            }
            Request::RegistryExport {
                out,
                include_secrets,
            } => {
                let p = out.as_deref().map(std::path::Path::new);
                Ok(serde_json::to_value(registry::export_registry(p, include_secrets)?).unwrap())
            }
            Request::RegistryImport { json, replace } => {
                Ok(serde_json::to_value(registry::import_registry_json(&json, replace)?).unwrap())
            }
            Request::RegistryRun {
                name,
                args,
                passkey,
            } => {
                let entry = registry::get_entry(&name)?;
                if entry.requires_elevation {
                    self.auth
                        .require_authorized(&format!("registry_run:{name}"), passkey.as_deref())?;
                }
                Ok(serde_json::to_value(registry::run_registered_entry(&name, &args)?).unwrap())
            }
            /* --- Passkey Auth --- */
            Request::AuthStatus => Ok(serde_json::to_value(self.auth.status()).unwrap()),
            Request::AuthEnroll {
                issuer,
                account,
                secret_base32,
                force,
            } => {
                let res = match secret_base32 {
                    Some(sec) => self.auth.enroll_secret(&issuer, &account, &sec, force)?,
                    None => self.auth.enroll(&issuer, &account, force)?,
                };
                Ok(serde_json::to_value(res).unwrap())
            }
            Request::AuthVerify { code } => {
                let valid = self.auth.verify_code(&code, false)?;
                Ok(json!({ "valid": valid }))
            }
            Request::AuthUnlock { code, ttl_secs } => {
                Ok(serde_json::to_value(self.auth.unlock(&code, ttl_secs)?).unwrap())
            }
            Request::AuthLock => {
                self.auth.lock();
                Ok(json!({ "unlocked": false }))
            }
            Request::AuthRevoke { code, force } => {
                self.auth.revoke(code.as_deref(), force)?;
                Ok(json!({ "revoked": true }))
            }
            /* --- Hard Runtime Policy --- */
            Request::PolicyShow => Ok(serde_json::to_value(policy::load_policy()).unwrap()),
            Request::PolicySet { patch, passkey } => {
                self.auth
                    .require_authorized("policy_set", passkey.as_deref())?;
                Ok(serde_json::to_value(policy::apply_patch(patch)?).unwrap())
            }
            Request::PolicyReset { passkey } => {
                self.auth
                    .require_authorized("policy_reset", passkey.as_deref())?;
                Ok(serde_json::to_value(policy::reset_policy()?).unwrap())
            }
            Request::PolicyExport { out } => {
                let p = out.as_deref().map(std::path::Path::new);
                Ok(serde_json::to_value(policy::export_policy(p)?).unwrap())
            }
            Request::PolicyImport { json, passkey } => {
                self.auth
                    .require_authorized("policy_import", passkey.as_deref())?;
                Ok(serde_json::to_value(policy::import_policy(&json)?).unwrap())
            }
            /* --- Native Anywhere Overlays --- */
            Request::Prompt {
                header,
                initial,
                at_cursor,
                timeout_ms,
                attachment,
                handler,
                hud,
            } => Ok(serde_json::to_value(overlay::run_prompt(
                &header,
                &initial,
                at_cursor,
                timeout_ms,
                attachment,
                handler.as_deref(),
                hud,
            )?)
            .unwrap()),
            Request::Sketch {
                out,
                full_screen,
                padding,
                timeout_ms,
                handler,
                hud,
            } => Ok(serde_json::to_value(overlay::run_sketch(
                &out,
                full_screen,
                padding,
                timeout_ms,
                handler.as_deref(),
                hud,
            )?)
            .unwrap()),
            Request::Snip {
                out,
                timeout_ms,
                chain_prompt,
                handler,
                hud,
            } => Ok(serde_json::to_value(overlay::run_snip(
                &out,
                timeout_ms,
                chain_prompt,
                handler.as_deref(),
                hud,
            )?)
            .unwrap()),
            Request::Pick { copy, timeout_ms } => {
                Ok(serde_json::to_value(overlay::run_pick(copy, timeout_ms)?).unwrap())
            }
            Request::Hud {
                title,
                text,
                ttl_ms,
                x,
                y,
            } => Ok(serde_json::to_value(overlay::show_hud(&title, &text, ttl_ms, x, y)?).unwrap()),
        }
    }

    pub fn do_snapshot(
        &self,
        target: &WindowTarget,
        interactive: bool,
        max_depth: u32,
        max_nodes: usize,
        diff: bool,
    ) -> Result<Snapshot> {
        if let Some(ref cdp_spec) = target.cdp {
            let mut store = self
                .cdp
                .lock()
                .map_err(|_| WinCtlError::new(ErrorCode::Internal, "CDP lock poisoned"))?;
            return cdp_snapshot(&mut store, cdp_spec, interactive, max_nodes, diff);
        }
        let win = resolve_target(target)?;
        check_elevation_compat(&win)?;
        self.uia
            .snapshot(win, interactive, max_depth, max_nodes, diff)
    }

    #[allow(clippy::too_many_arguments)]
    fn do_click(
        &self,
        ref_id: Option<String>,
        x: Option<i32>,
        y: Option<i32>,
        target: &WindowTarget,
        mode: InputMode,
        button: MouseButton,
        double: bool,
        focus: bool,
        force: bool,
    ) -> Result<ActionResult> {
        if let Some(ref rid) = ref_id {
            if mode == InputMode::Cdp || rid.starts_with('c') {
                let store = self
                    .cdp
                    .lock()
                    .map_err(|_| WinCtlError::new(ErrorCode::Internal, "CDP lock poisoned"))?;
                return cdp_click_ref(&store, rid, button, double);
            }

            let cached = self
                .uia
                .lookup_ref(rid)
                .ok_or_else(|| WinCtlError::stale_ref(format!("unknown or stale ref '{rid}'")))?;
            let (cx, cy) = cached.element.rect.center();

            // Tier 1: headless UIA invoke/toggle/select for single left click
            if button == MouseButton::Left
                && !double
                && matches!(mode, InputMode::Auto | InputMode::Uia)
            {
                match self.uia.invoke_ref(rid) {
                    Ok(res) => return Ok(res),
                    Err(_) if mode == InputMode::Auto => {}
                    Err(e) => return Err(e),
                }
            }

            // Tier 2: background PostMessage
            if matches!(mode, InputMode::Background) || (mode == InputMode::Auto && !focus) {
                return background_click(cached.hwnd, cx, cy, button, double, Some(rid.clone()));
            }

            // Tier 3: foreground SendInput
            if focus {
                let _ = focus_window(&WindowTarget {
                    hwnd: Some(cached.hwnd),
                    ..Default::default()
                });
                std::thread::sleep(Duration::from_millis(30));
            }
            return foreground_click(cached.hwnd, cx, cy, button, double, force, Some(rid.clone()));
        }

        let (px, py) = match (x, y) {
            (Some(px), Some(py)) => (px, py),
            _ => {
                return Err(WinCtlError::invalid(
                    "click requires either <ref_id> or --x and --y",
                ))
            }
        };
        let win = resolve_target(target)?;
        check_elevation_compat(&win)?;
        if mode == InputMode::Background {
            return background_click(win.hwnd, px, py, button, double, None);
        }
        if focus {
            let _ = focus_window(&WindowTarget {
                hwnd: Some(win.hwnd),
                ..Default::default()
            });
            std::thread::sleep(Duration::from_millis(30));
        }
        foreground_click(win.hwnd, px, py, button, double, force, None)
    }

    #[allow(clippy::too_many_arguments)]
    fn do_type(
        &self,
        ref_id: Option<String>,
        text: &str,
        target: &WindowTarget,
        mode: InputMode,
        clear: bool,
        enter: bool,
        focus: bool,
        force: bool,
    ) -> Result<ActionResult> {
        if let Some(ref rid) = ref_id {
            if mode == InputMode::Cdp || rid.starts_with('c') {
                let store = self
                    .cdp
                    .lock()
                    .map_err(|_| WinCtlError::new(ErrorCode::Internal, "CDP lock poisoned"))?;
                return cdp_type_ref(&store, rid, text, enter);
            }

            let cached = self
                .uia
                .lookup_ref(rid)
                .ok_or_else(|| WinCtlError::stale_ref(format!("unknown or stale ref '{rid}'")))?;

            // Tier 1: headless ValuePattern::SetValue (replaces value cleanly)
            if !enter && matches!(mode, InputMode::Auto | InputMode::Uia) {
                match self.uia.set_value_ref(rid, text) {
                    Ok(res) => return Ok(res),
                    Err(_) if mode == InputMode::Auto => {}
                    Err(e) => return Err(e),
                }
            }

            // Tier 3: click/focus + Unicode SendInput
            let (cx, cy) = cached.element.rect.center();
            if focus || mode == InputMode::Foreground {
                let _ = focus_window(&WindowTarget {
                    hwnd: Some(cached.hwnd),
                    ..Default::default()
                });
                std::thread::sleep(Duration::from_millis(30));
                let _ = foreground_click(
                    cached.hwnd,
                    cx,
                    cy,
                    MouseButton::Left,
                    false,
                    force,
                    Some(rid.clone()),
                );
                std::thread::sleep(Duration::from_millis(20));
            }
            return foreground_type_unicode(
                cached.hwnd,
                text,
                clear,
                enter,
                force,
                Some(rid.clone()),
            );
        }

        let win = resolve_target(target)?;
        check_elevation_compat(&win)?;
        if focus {
            let _ = focus_window(&WindowTarget {
                hwnd: Some(win.hwnd),
                ..Default::default()
            });
            std::thread::sleep(Duration::from_millis(30));
        }
        foreground_type_unicode(win.hwnd, text, clear, enter, force, None)
    }

    #[allow(clippy::too_many_arguments)]
    fn do_scroll(
        &self,
        ref_id: Option<String>,
        x: Option<i32>,
        y: Option<i32>,
        dy: i32,
        target: &WindowTarget,
        mode: InputMode,
        focus: bool,
        force: bool,
    ) -> Result<ActionResult> {
        if let Some(ref rid) = ref_id {
            let cached = self
                .uia
                .lookup_ref(rid)
                .ok_or_else(|| WinCtlError::stale_ref(format!("unknown or stale ref '{rid}'")))?;
            if matches!(mode, InputMode::Auto | InputMode::Uia) {
                if let Ok(res) = self.uia.scroll_ref(rid, dy) {
                    return Ok(res);
                }
            }
            let (cx, cy) = cached.element.rect.center();
            if mode == InputMode::Foreground || focus {
                if focus {
                    let _ = focus_window(&WindowTarget {
                        hwnd: Some(cached.hwnd),
                        ..Default::default()
                    });
                }
                return foreground_scroll(cached.hwnd, cx, cy, dy, force, Some(rid.clone()));
            }
            return background_scroll(cached.hwnd, cx, cy, dy, Some(rid.clone()));
        }

        let win = resolve_target(target)?;
        let (px, py) = (
            x.unwrap_or_else(|| win.rect.center().0),
            y.unwrap_or_else(|| win.rect.center().1),
        );
        if mode == InputMode::Foreground || focus {
            if focus {
                let _ = focus_window(&WindowTarget {
                    hwnd: Some(win.hwnd),
                    ..Default::default()
                });
            }
            foreground_scroll(win.hwnd, px, py, dy, force, None)
        } else {
            background_scroll(win.hwnd, px, py, dy, None)
        }
    }

    fn do_shot(
        &self,
        target: &WindowTarget,
        out: &str,
        screen: bool,
        max_dim: u32,
        som: bool,
    ) -> Result<crate::protocol::ShotResult> {
        if screen {
            return capture_and_save(None, out, max_dim, None);
        }
        let win = resolve_target(target)?;
        if som {
            let snap = self.uia.snapshot(win.clone(), true, 12, 200, false)?;
            capture_and_save(
                Some(&win),
                out,
                max_dim,
                Some((&snap.elements, &snap.snapshot_id)),
            )
        } else {
            capture_and_save(Some(&win), out, max_dim, None)
        }
    }

    fn do_wait(
        &self,
        target: &WindowTarget,
        text: Option<String>,
        gone: Option<String>,
        title: Option<String>,
        ms: Option<u64>,
        timeout_ms: u64,
    ) -> Result<WaitResult> {
        let start = Instant::now();
        if let Some(delay) = ms {
            std::thread::sleep(Duration::from_millis(delay));
            return Ok(WaitResult {
                matched: true,
                condition: format!("sleep({delay}ms)"),
                elapsed_ms: start.elapsed().as_millis() as u64,
                detail: None,
            });
        }

        let deadline = start + Duration::from_millis(timeout_ms.max(50));

        // Event-driven wait: subscribe to native OS WinEvents so we wake immediately on changes
        let (tx, rx) = mpsc::channel::<()>();
        let watch_opts = WatchOptions {
            target: if title.is_some() {
                WindowTarget::default()
            } else {
                target.clone()
            },
            event_mask: EventKind::Create.mask_bit()
                | EventKind::Destroy.mask_bit()
                | EventKind::Show.mask_bit()
                | EventKind::Hide.mask_bit()
                | EventKind::Title.mask_bit()
                | EventKind::Value.mask_bit()
                | EventKind::Foreground.mask_bit(),
            debounce_ms: 20,
            ..Default::default()
        };
        let _stream = EventStreamHandle::start(watch_opts, move |_| {
            let _ = tx.send(());
        })
        .ok();

        let cond_label = if let Some(ref t) = title {
            format!("title~={t}")
        } else if let Some(ref t) = text {
            format!("text~={t}")
        } else if let Some(ref g) = gone {
            format!("gone~={g}")
        } else {
            return Err(WinCtlError::invalid(
                "wait requires one of --ms, --title, --text, or --gone",
            ));
        };

        loop {
            if let Some(ref title_needle) = title {
                let needle_l = title_needle.to_ascii_lowercase();
                if let Some(w) = list_windows(false)
                    .into_iter()
                    .find(|w| w.title.to_ascii_lowercase().contains(&needle_l))
                {
                    return Ok(WaitResult {
                        matched: true,
                        condition: cond_label,
                        elapsed_ms: start.elapsed().as_millis() as u64,
                        detail: Some(format!("{} '{}'", w.hwnd_hex, w.title)),
                    });
                }
            } else if let Some(ref text_needle) = text {
                let needle_l = text_needle.to_ascii_lowercase();
                if let Ok(snap) = self.do_snapshot(target, false, 10, 400, false) {
                    if let Some(el) = snap.elements.iter().find(|e| {
                        e.name.to_ascii_lowercase().contains(&needle_l)
                            || e.value
                                .as_deref()
                                .map(|v| v.to_ascii_lowercase().contains(&needle_l))
                                .unwrap_or(false)
                    }) {
                        return Ok(WaitResult {
                            matched: true,
                            condition: cond_label,
                            elapsed_ms: start.elapsed().as_millis() as u64,
                            detail: Some(format!("{} {} '{}'", el.id, el.role, el.name)),
                        });
                    }
                }
            } else if let Some(ref gone_needle) = gone {
                let needle_l = gone_needle.to_ascii_lowercase();
                let still_there = match self.do_snapshot(target, false, 10, 400, false) {
                    Ok(snap) => snap.elements.iter().any(|e| {
                        e.name.to_ascii_lowercase().contains(&needle_l)
                            || e.value
                                .as_deref()
                                .map(|v| v.to_ascii_lowercase().contains(&needle_l))
                                .unwrap_or(false)
                    }),
                    Err(_) => false,
                };
                if !still_there {
                    return Ok(WaitResult {
                        matched: true,
                        condition: cond_label,
                        elapsed_ms: start.elapsed().as_millis() as u64,
                        detail: Some("element no longer present".to_string()),
                    });
                }
            }

            let now = Instant::now();
            if now >= deadline {
                return Err(WinCtlError::new(
                    ErrorCode::Timeout,
                    format!("wait timed out after {timeout_ms}ms for {cond_label}"),
                ));
            }
            let slice = (deadline - now).min(Duration::from_millis(250));
            let _ = rx.recv_timeout(slice);
            // Drain coalesced events
            while rx.try_recv().is_ok() {}
        }
    }

    fn do_batch(&self, steps: Vec<Request>, continue_on_error: bool) -> BatchResult {
        let start = Instant::now();
        let total = steps.len();
        let mut results = Vec::with_capacity(total);
        let mut all_ok = true;

        for (idx, step) in steps.into_iter().enumerate() {
            let op = request_op_name(&step).to_string();
            let s_start = Instant::now();
            let resp = self.execute(step);
            let s_elapsed = s_start.elapsed().as_millis() as u64;
            let ok = resp.ok;
            results.push(BatchStepResult {
                index: idx,
                op,
                ok,
                elapsed_ms: s_elapsed,
                data: resp.data,
                error: resp.error,
            });
            if !ok {
                all_ok = false;
                if !continue_on_error {
                    break;
                }
            }
        }

        BatchResult {
            ok: all_ok,
            completed: results.len(),
            total,
            elapsed_ms: start.elapsed().as_millis() as u64,
            steps: results,
        }
    }
}

pub fn request_op_name(req: &Request) -> &'static str {
    match req {
        Request::Ping => "ping",
        Request::Status => "status",
        Request::Shutdown => "shutdown",
        Request::Windows { .. } => "windows",
        Request::CdpTargets { .. } => "cdp_targets",
        Request::Focus { .. } => "focus",
        Request::Close { .. } => "close",
        Request::WindowState { .. } => "window_state",
        Request::WindowBounds { .. } => "window_bounds",
        Request::Open { .. } => "open",
        Request::Launch { .. } => "launch",
        Request::Snapshot { .. } => "snapshot",
        Request::Click { .. } => "click",
        Request::Type { .. } => "type",
        Request::Key { .. } => "key",
        Request::Scroll { .. } => "scroll",
        Request::Drag { .. } => "drag",
        Request::Navigate { .. } => "navigate",
        Request::Eval { .. } => "eval",
        Request::Shot { .. } => "shot",
        Request::Wait { .. } => "wait",
        Request::Watch { .. } => "watch",
        Request::Batch { .. } => "batch",
        Request::AudioList { .. } => "audio_list",
        Request::AudioVolume { .. } => "audio_volume",
        Request::AudioMute { .. } => "audio_mute",
        Request::DisplayList => "display_list",
        Request::DisplayBrightness { .. } => "display_brightness",
        Request::DisplayVcpGet { .. } => "display_vcp_get",
        Request::DisplayVcpSet { .. } => "display_vcp_set",
        Request::WifiStatus => "wifi_status",
        Request::WifiNetworks { .. } => "wifi_networks",
        Request::WifiConnect { .. } => "wifi_connect",
        Request::WifiDisconnect { .. } => "wifi_disconnect",
        Request::WifiRadio { .. } => "wifi_radio",
        Request::NetList { .. } => "net_list",
        Request::NetSetState { .. } => "net_set_state",
        Request::RegistryAdd { .. } => "registry_add",
        Request::RegistryRemove { .. } => "registry_remove",
        Request::RegistryGet { .. } => "registry_get",
        Request::RegistryList { .. } => "registry_list",
        Request::RegistryDefaultProxy { .. } => "registry_default_proxy",
        Request::RegistryHandlerStatus => "registry_handler_status",
        Request::RegistryHandlerSet { .. } => "registry_handler_set",
        Request::RegistryHandlerFallback { .. } => "registry_handler_fallback",
        Request::RegistryExport { .. } => "registry_export",
        Request::RegistryImport { .. } => "registry_import",
        Request::RegistryRun { .. } => "registry_run",
        Request::AuthStatus => "auth_status",
        Request::AuthEnroll { .. } => "auth_enroll",
        Request::AuthVerify { .. } => "auth_verify",
        Request::AuthUnlock { .. } => "auth_unlock",
        Request::AuthLock => "auth_lock",
        Request::AuthRevoke { .. } => "auth_revoke",
        Request::PolicyShow => "policy_show",
        Request::PolicySet { .. } => "policy_set",
        Request::PolicyReset { .. } => "policy_reset",
        Request::PolicyExport { .. } => "policy_export",
        Request::PolicyImport { .. } => "policy_import",
        Request::Prompt { .. } => "prompt",
        Request::Sketch { .. } => "sketch",
        Request::Snip { .. } => "snip",
        Request::Pick { .. } => "pick",
        Request::Hud { .. } => "hud",
    }
}
