use winctl_core::auth::{AuthStatus, EnrollResult, UnlockResult};
use winctl_core::hardware::{
    AudioEndpoint, BrightnessSetResult, DisplayInfo, NetAdapter, VcpValue, WifiInterface,
    WifiNetwork,
};
use winctl_core::logging::AuditRecord;
use winctl_core::protocol::{
    ActionResult, BatchResult, CdpTarget, DaemonStatus, DesktopEvent, DoctorReport, ShotResult,
    Snapshot, WaitResult, WindowInfo,
};
use winctl_core::registry::{ImportResult, RegistryEntry, ToolRunResult};

pub fn format_windows(wins: &[WindowInfo]) -> String {
    let mut out = String::new();
    for w in wins {
        let flags = format!(
            "{}{}{}",
            if w.active { "*" } else { " " },
            if w.minimized { "m" } else { " " },
            if w.elevated { "!" } else { " " },
        );
        out.push_str(&format!(
            "{} {} pid={:<6} {:<18} [{:<16}] [{},{},{}x{}] {}\n",
            flags,
            w.hwnd_hex,
            w.pid,
            truncate(&w.exe, 18),
            truncate(&w.framework, 16),
            w.rect.x,
            w.rect.y,
            w.rect.w,
            w.rect.h,
            truncate(&w.title, 72)
        ));
    }
    out
}

pub fn format_snapshot(snap: &Snapshot) -> String {
    let mut out = format!(
        "win {} \"{}\" pid={} backend={} [{},{} {}x{}] snap={} ({}ms, {} refs/{} nodes{})\n",
        snap.window.hwnd_hex,
        truncate(&snap.window.title, 60),
        snap.window.pid,
        snap.backend,
        snap.window.rect.x,
        snap.window.rect.y,
        snap.window.rect.w,
        snap.window.rect.h,
        snap.snapshot_id,
        snap.elapsed_ms,
        snap.elements.len(),
        snap.total_nodes,
        if snap.truncated { ", truncated" } else { "" }
    );

    if let Some(ref diff) = snap.diff {
        out.push_str(&format!(
            "diff vs {}: +{} ~{} -{}\n",
            diff.previous_id,
            diff.added.len(),
            diff.changed.len(),
            diff.removed_count
        ));
        for e in &diff.added {
            out.push_str(&format!("+ {}\n", format_element_line(e)));
        }
        for c in &diff.changed {
            out.push_str(&format!(
                "~ {:<4} {:<10} \"{}\" {}: \"{}\" -> \"{}\"\n",
                c.id,
                c.role,
                truncate(&c.name, 36),
                c.field,
                truncate(&c.before, 32),
                truncate(&c.after, 32)
            ));
        }
        return out;
    }

    for e in &snap.elements {
        out.push_str(&format_element_line(e));
        out.push('\n');
    }
    out
}

fn format_element_line(e: &winctl_core::protocol::ElementInfo) -> String {
    let mut extras = Vec::new();
    if let Some(ref v) = e.value {
        extras.push(format!("val=\"{}\"", truncate(v, 40)));
    }
    if let Some(c) = e.checked {
        extras.push(format!("checked={c}"));
    }
    if let Some(s) = e.selected {
        if s {
            extras.push("selected".to_string());
        }
    }
    if !e.enabled {
        extras.push("disabled".to_string());
    }
    if !e.actions.is_empty() {
        extras.push(e.actions.join(","));
    }
    format!(
        "{:<4} {:<11} \"{}\" [{},{} {}x{}] {}",
        e.id,
        e.role,
        truncate(&e.name, 48),
        e.rect.x,
        e.rect.y,
        e.rect.w,
        e.rect.h,
        extras.join(" ")
    )
}

pub fn format_action(a: &ActionResult) -> String {
    let pt = a
        .point
        .map(|(x, y)| format!(" @({x},{y})"))
        .unwrap_or_default();
    let rf = a
        .target_ref
        .as_deref()
        .map(|r| format!(" ref={r}"))
        .unwrap_or_default();
    let note = a
        .note
        .as_deref()
        .map(|n| format!(" ({n})"))
        .unwrap_or_default();
    format!(
        "ok {} via {}{}{} hwnd=0x{:X} ({}ms){}",
        a.action, a.tier, rf, pt, a.hwnd, a.elapsed_ms, note
    )
}

pub fn format_shot(s: &ShotResult) -> String {
    format!(
        "saved {} ({}x{}, orig {}x{}, scale={:.3}, origin={},{}, som={}, {}ms)",
        s.path,
        s.width,
        s.height,
        s.orig_width,
        s.orig_height,
        s.scale,
        s.origin.0,
        s.origin.1,
        s.som_count,
        s.elapsed_ms
    )
}

pub fn format_wait(w: &WaitResult) -> String {
    format!(
        "matched {} in {}ms{}",
        w.condition,
        w.elapsed_ms,
        w.detail
            .as_deref()
            .map(|d| format!(" ({d})"))
            .unwrap_or_default()
    )
}

pub fn format_batch(b: &BatchResult) -> String {
    let mut out = format!(
        "batch {} ({}/{} steps, {}ms)\n",
        if b.ok { "ok" } else { "failed" },
        b.completed,
        b.total,
        b.elapsed_ms
    );
    for s in &b.steps {
        let status = if s.ok { "ok" } else { "ERR" };
        let err = s
            .error
            .as_ref()
            .map(|e| format!(" [{:?}] {}", e.code, e.message))
            .unwrap_or_default();
        out.push_str(&format!("  #{} {:<10} {} ({}ms){}\n", s.index, s.op, status, s.elapsed_ms, err));
    }
    out
}

pub fn format_cdp_targets(targets: &[CdpTarget]) -> String {
    if targets.is_empty() {
        return "no CDP targets found\n".to_string();
    }
    let mut out = String::new();
    for t in targets {
        out.push_str(&format!(
            ":{} [{}] \"{}\" {}\n  ws={}\n",
            t.port,
            t.target_type,
            truncate(&t.title, 48),
            truncate(&t.url, 64),
            t.ws_url
        ));
    }
    out
}

pub fn format_event_compact(ev: &DesktopEvent) -> String {
    format!(
        "#{:<4} {:?} hwnd=0x{:08X} pid={} {} \"{}\"",
        ev.seq,
        ev.kind,
        ev.hwnd,
        ev.pid,
        ev.exe,
        truncate(&ev.title, 56)
    )
}

pub fn format_daemon_status(st: &DaemonStatus) -> String {
    format!(
        "daemon running={} pid={} pipe={} uptime={}s requests={} snapshots={} refs={} streams={}",
        st.running,
        st.pid,
        st.pipe,
        st.uptime_secs,
        st.requests_served,
        st.cached_snapshots,
        st.cached_refs,
        st.active_streams
    )
}

pub fn format_doctor(d: &DoctorReport) -> String {
    format!(
        "winctl {} (abi={}) ok={}\npid={} elevated={} dpi_v2={} vscreen=[{},{} {}x{}]\nuia_ok={} ({}ms) winevent_ok={} windows={} cdp_targets={} daemon_running={}\nlog={}",
        d.version,
        d.abi_version,
        d.ok,
        d.pid,
        d.elevated,
        d.dpi_aware,
        d.virtual_screen.x,
        d.virtual_screen.y,
        d.virtual_screen.w,
        d.virtual_screen.h,
        d.uia_ok,
        d.uia_init_ms,
        d.winevent_ok,
        d.visible_windows,
        d.cdp_targets,
        d.daemon_running,
        d.log_file
    )
}

pub fn format_logs(records: &[AuditRecord]) -> String {
    let mut out = String::new();
    for r in records {
        let err = r
            .error
            .as_deref()
            .map(|e| format!(" err={e}"))
            .unwrap_or_default();
        let det = r
            .detail
            .as_deref()
            .map(|d| format!(" {d}"))
            .unwrap_or_default();
        out.push_str(&format!(
            "{} {:<5} {:<6} {:<12} ok={:<5} {:>4}ms{}{}\n",
            r.ts_ms, r.level, r.role, r.op, r.ok, r.elapsed_ms, det, err
        ));
    }
    out
}

pub fn format_audio_list(eps: &[AudioEndpoint]) -> String {
    let mut out = String::new();
    for e in eps {
        out.push_str(&format!(
            "{} [{:<7}] {:>3}% ({:>6.1} dB) {} {}\n",
            if e.default { "*" } else { " " },
            e.flow,
            e.volume_pct,
            e.volume_db,
            if e.muted { "MUTED" } else { "     " },
            e.name
        ));
    }
    out
}

pub fn format_audio_one(e: &AudioEndpoint) -> String {
    format!(
        "{} [{}] {}% ({:.1} dB) muted={}",
        e.name, e.flow, e.volume_pct, e.volume_db, e.muted
    )
}

pub fn format_displays(ds: &[DisplayInfo]) -> String {
    let mut out = String::new();
    for d in ds {
        let caps = format!(
            "ddcci={} lcd={} gamma={}%",
            d.ddcci_supported, d.lcd_supported, d.gamma_pct
        );
        out.push_str(&format!(
            "{} #{} {} [{}x{} @{},{}] brightness={}% ({}) {}\n",
            if d.primary { "*" } else { " " },
            d.index,
            d.device_name,
            d.rect.w,
            d.rect.h,
            d.rect.x,
            d.rect.y,
            d.brightness_pct,
            caps,
            d.description
        ));
    }
    out
}

pub fn format_brightness_set(b: &BrightnessSetResult) -> String {
    format!("display #{} brightness={}% via {}", b.index, b.level, b.method)
}

pub fn format_vcp(v: &VcpValue) -> String {
    format!(
        "display #{} VCP 0x{:02X} cur={} max={}",
        v.index, v.code, v.current, v.max
    )
}

pub fn format_wifi_status(ifaces: &[WifiInterface]) -> String {
    if ifaces.is_empty() {
        return "no Wi-Fi interfaces found\n".to_string();
    }
    let mut out = String::new();
    for w in ifaces {
        out.push_str(&format!(
            "{} [{}] ssid=\"{}\" sig={}% phy={} ch={} rx={}k tx={}k radio=sw:{:?}/hw:{:?}\n",
            w.description,
            w.state,
            w.ssid,
            w.signal_pct,
            w.phy,
            w.channel,
            w.rx_kbps,
            w.tx_kbps,
            w.radio_sw_on,
            w.radio_hw_on
        ));
    }
    out
}

pub fn format_wifi_networks(nets: &[WifiNetwork]) -> String {
    let mut out = String::new();
    for n in nets {
        out.push_str(&format!(
            "{} {:>3}% {:<4} {:<32} profile=\"{}\"\n",
            if n.connected { "*" } else { " " },
            n.signal_pct,
            if n.secured { "sec" } else { "open" },
            truncate(&n.ssid, 32),
            n.profile
        ));
    }
    out
}

pub fn format_net_list(adapters: &[NetAdapter]) -> String {
    let mut out = String::new();
    for a in adapters {
        out.push_str(&format!(
            "#{:<2} {:<24} [{:<8}] {:<12} {:>6}Mbps {:<15} {:<17} {}\n",
            a.if_index,
            truncate(&a.name, 24),
            a.kind,
            a.status,
            a.tx_mbps,
            a.ipv4,
            a.mac,
            truncate(&a.description, 44)
        ));
    }
    out
}

pub fn format_registry_list(entries: &[RegistryEntry]) -> String {
    if entries.is_empty() {
        return "registry is empty\n".to_string();
    }
    let mut out = String::new();
    for e in entries {
        let target = e
            .command
            .as_deref()
            .or(e.url.as_deref())
            .map(|s| truncate(s, 44))
            .unwrap_or_else(|| {
                e.cdp_port
                    .map(|p| format!("cdp:{p}"))
                    .unwrap_or_default()
            });
        out.push_str(&format!(
            "{} {:<18} [{:<7}] {}{} {}\n",
            if e.enabled { "*" } else { "-" },
            truncate(&e.name, 18),
            format!("{:?}", e.kind).to_ascii_lowercase(),
            if e.requires_elevation { "[elev] " } else { "" },
            target,
            if e.tags.is_empty() {
                String::new()
            } else {
                format!("tags={}", e.tags.join(","))
            }
        ));
    }
    out
}

pub fn format_tool_run(r: &ToolRunResult) -> String {
    format!(
        "ran '{}' exit={} ({}ms)\n{}{}",
        r.name, r.exit_code, r.elapsed_ms, r.stdout, r.stderr
    )
}

pub fn format_import(r: &ImportResult) -> String {
    format!("imported {} entries (mode={}, total={})", r.imported, r.mode, r.total)
}

pub fn format_auth_status(s: &AuthStatus) -> String {
    format!(
        "enrolled={} account={}:{} unlocked={} lease_rem={}s failed={} lockout={}s store={}",
        s.enrolled,
        s.issuer,
        s.account,
        s.unlocked,
        s.lease_remaining_secs,
        s.failed_attempts,
        s.locked_out_secs,
        s.storage_path
    )
}

pub fn format_enroll(e: &EnrollResult) -> String {
    format!(
        "passkey enrolled (DPAPI sealed)\nissuer={} account={} digits={} period={}s\nsecret_base32={}\notpauth_uri={}\nstore={}",
        e.issuer, e.account, e.digits, e.period_secs, e.secret_base32, e.otpauth_uri, e.storage_path
    )
}

pub fn format_unlock(u: &UnlockResult) -> String {
    format!("unlocked={} ttl={}s expires_ms={}", u.unlocked, u.ttl_secs, u.expires_ms)
}

fn truncate(s: &str, max: usize) -> String {
    let clean: String = s.chars().map(|c| if c == '\n' || c == '\r' { ' ' } else { c }).collect();
    if clean.chars().count() <= max {
        clean
    } else {
        let mut t: String = clean.chars().take(max.saturating_sub(1)).collect();
        t.push('~');
        t
    }
}
