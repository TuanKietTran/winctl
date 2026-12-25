use winctl_core::logging::AuditRecord;
use winctl_core::protocol::{
    ActionResult, BatchResult, CdpTarget, DaemonStatus, DesktopEvent, DoctorReport, ShotResult,
    Snapshot, WaitResult, WindowInfo,
};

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
