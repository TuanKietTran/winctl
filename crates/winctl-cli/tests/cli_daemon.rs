use std::io::Write;
use std::process::{Command, Stdio};

fn winctl_bin() -> &'static str {
    env!("CARGO_BIN_EXE_winctl")
}

#[test]
fn cli_daemon_lifecycle_batch_and_logs() {
    let pipe = format!("winctl-test-{}", std::process::id());
    let log_dir = std::env::temp_dir().join(format!("winctl_cli_logs_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&log_dir);

    let run = |args: &[&str]| {
        Command::new(winctl_bin())
            .env("WINCTL_PIPE", &pipe)
            .env("WINCTL_LOG_DIR", &log_dir)
            .args(args)
            .output()
            .expect("spawn winctl")
    };

    // 1. Auto-spawn daemon via `windows --json`
    let out = run(&["windows", "--json"]);
    assert!(
        out.status.success(),
        "windows failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let wins: serde_json::Value =
        serde_json::from_slice(&out.stdout).expect("valid windows JSON");
    assert!(wins.is_array());

    // 2. Daemon status reports running=true
    let st = run(&["daemon", "status", "--json"]);
    assert!(st.status.success());
    let st_json: serde_json::Value = serde_json::from_slice(&st.stdout).unwrap();
    assert_eq!(st_json["running"], true);
    assert!(st_json["requests_served"].as_u64().unwrap_or(0) >= 2);

    // 3. Batch over stdin via daemon
    let mut child = Command::new(winctl_bin())
        .env("WINCTL_PIPE", &pipe)
        .env("WINCTL_LOG_DIR", &log_dir)
        .args(["batch", "--json"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn batch");
    {
        let stdin = child.stdin.as_mut().unwrap();
        writeln!(stdin, "{{\"op\":\"ping\"}}").unwrap();
        writeln!(stdin, "{{\"op\":\"windows\",\"all\":false}}").unwrap();
    }
    let bout = child.wait_with_output().unwrap();
    assert!(
        bout.status.success(),
        "batch failed: {}",
        String::from_utf8_lossy(&bout.stderr)
    );
    let bjson: serde_json::Value = serde_json::from_slice(&bout.stdout).unwrap();
    assert_eq!(bjson["ok"], true);
    assert_eq!(bjson["completed"], 2);

    // 4. Doctor passes and sees daemon
    let doc = run(&["doctor", "--json"]);
    assert!(doc.status.success());
    let djson: serde_json::Value = serde_json::from_slice(&doc.stdout).unwrap();
    assert_eq!(djson["ok"], true);
    assert_eq!(djson["uia_ok"], true);
    assert_eq!(djson["winevent_ok"], true);
    assert_eq!(djson["daemon_running"], true);

    // 5. Watch stream completes cleanly with --duration-ms
    let wout = run(&["watch", "--duration-ms", "200", "--json"]);
    assert!(
        wout.status.success(),
        "watch failed: {}",
        String::from_utf8_lossy(&wout.stderr)
    );

    // 6. Audit logs recorded operations
    let lout = run(&["logs", "--tail", "20", "--json"]);
    assert!(lout.status.success());
    let ljson: serde_json::Value = serde_json::from_slice(&lout.stdout).unwrap();
    assert!(ljson.as_array().map(|a| !a.is_empty()).unwrap_or(false));

    // 7. Stop daemon cleanly
    let stop = run(&["daemon", "stop", "--json"]);
    assert!(stop.status.success());

    let _ = std::fs::remove_dir_all(&log_dir);
}
