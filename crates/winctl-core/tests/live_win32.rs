use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{COLOR_WINDOW, HBRUSH};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    BS_AUTOCHECKBOX, BS_PUSHBUTTON, CreateWindowExW, DefWindowProcW, DestroyWindow,
    DispatchMessageW, ES_AUTOHSCROLL, GetMessageW, GetWindowTextW, HMENU, MSG, PostMessageW,
    PostQuitMessage, RegisterClassW, SW_SHOWNOACTIVATE, SetWindowTextW, ShowWindow,
    TranslateMessage, WM_CLOSE, WM_COMMAND, WM_DESTROY, WNDCLASSW, WS_BORDER, WS_CHILD,
    WS_OVERLAPPEDWINDOW, WS_VISIBLE,
};

use winctl_core::engine::Engine;
use winctl_core::protocol::{
    ActionResult, BatchResult, EventKind, InputMode, MouseButton, Request, ShotResult, Snapshot,
    WaitResult, WatchOptions, WindowTarget,
};
use winctl_core::win32::{hwnd_from_u64, hwnd_to_u64, list_windows};

const ID_BTN: usize = 1001;
const ID_CHK: usize = 1002;
const ID_EDIT: usize = 1003;

static BTN_CLICKS: AtomicUsize = AtomicUsize::new(0);

fn wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
}

unsafe extern "system" fn fixture_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_COMMAND => {
            let id = wparam.0 & 0xFFFF;
            if id == ID_BTN {
                BTN_CLICKS.fetch_add(1, Ordering::SeqCst);
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

struct FixtureWindow {
    hwnd: u64,
    edit_hwnd: u64,
    thread: Option<thread::JoinHandle<()>>,
}

impl FixtureWindow {
    fn spawn(title: &str) -> Self {
        let title_owned = title.to_string();
        let (tx, rx) = mpsc::channel::<(u64, u64)>();

        let handle = thread::spawn(move || unsafe {
            let hinst = GetModuleHandleW(None).unwrap();
            let class_name = wide("WinCtlFixtureWindowClass");
            let wc = WNDCLASSW {
                lpfnWndProc: Some(fixture_wndproc),
                hInstance: hinst.into(),
                hbrBackground: HBRUSH((COLOR_WINDOW.0 + 1) as *mut _),
                lpszClassName: PCWSTR(class_name.as_ptr()),
                ..Default::default()
            };
            let _ = RegisterClassW(&wc);

            let t_w = wide(&title_owned);
            let hwnd = CreateWindowExW(
                Default::default(),
                PCWSTR(class_name.as_ptr()),
                PCWSTR(t_w.as_ptr()),
                WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                80,
                80,
                420,
                260,
                None,
                None,
                hinst,
                None,
            )
            .expect("CreateWindowExW main");

            let btn_cls = wide("BUTTON");
            let btn_txt = wide("Fire Action");
            let _ = CreateWindowExW(
                Default::default(),
                PCWSTR(btn_cls.as_ptr()),
                PCWSTR(btn_txt.as_ptr()),
                WS_CHILD | WS_VISIBLE | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(BS_PUSHBUTTON as u32),
                20,
                20,
                140,
                34,
                hwnd,
                HMENU(ID_BTN as *mut _),
                hinst,
                None,
            );

            let chk_txt = wide("Enable Flag");
            let _ = CreateWindowExW(
                Default::default(),
                PCWSTR(btn_cls.as_ptr()),
                PCWSTR(chk_txt.as_ptr()),
                WS_CHILD | WS_VISIBLE | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(BS_AUTOCHECKBOX as u32),
                20,
                70,
                160,
                28,
                hwnd,
                HMENU(ID_CHK as *mut _),
                hinst,
                None,
            );

            let edit_cls = wide("EDIT");
            let edit_txt = wide("initial");
            let edit_hwnd = CreateWindowExW(
                Default::default(),
                PCWSTR(edit_cls.as_ptr()),
                PCWSTR(edit_txt.as_ptr()),
                WS_CHILD | WS_VISIBLE | WS_BORDER | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(ES_AUTOHSCROLL as u32),
                20,
                115,
                280,
                28,
                hwnd,
                HMENU(ID_EDIT as *mut _),
                hinst,
                None,
            )
            .expect("CreateWindowExW edit");

            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            let _ = tx.send((hwnd_to_u64(hwnd), hwnd_to_u64(edit_hwnd)));

            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        });

        let (hwnd, edit_hwnd) = rx.recv_timeout(Duration::from_secs(3)).expect("fixture ready");
        thread::sleep(Duration::from_millis(80));
        Self {
            hwnd,
            edit_hwnd,
            thread: Some(handle),
        }
    }

    fn edit_text(&self) -> String {
        unsafe {
            let mut buf = [0u16; 256];
            let n = GetWindowTextW(hwnd_from_u64(self.edit_hwnd), &mut buf);
            String::from_utf16_lossy(&buf[..n as usize])
        }
    }

    fn set_title(&self, title: &str) {
        let w = wide(title);
        unsafe {
            let _ = SetWindowTextW(hwnd_from_u64(self.hwnd), PCWSTR(w.as_ptr()));
        }
    }
}

impl Drop for FixtureWindow {
    fn drop(&mut self) {
        unsafe {
            let _ = PostMessageW(hwnd_from_u64(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
    }
}

#[test]
fn live_win32_uia_headless_actions_capture_diff_batch_and_events() {
    BTN_CLICKS.store(0, Ordering::SeqCst);
    let title = format!("WinCtl Live Fixture {}", std::process::id());
    let fix = FixtureWindow::spawn(&title);
    let engine = Engine::new("test").expect("Engine::new");

    // 1. Window enumeration sees fixture
    let wins = list_windows(false);
    let found = wins.iter().find(|w| w.hwnd == fix.hwnd).expect("fixture in list_windows");
    assert_eq!(found.framework, "win32");

    let target = WindowTarget {
        hwnd: Some(fix.hwnd),
        ..Default::default()
    };

    // 2. Bulk-cached UIA snapshot finds button, checkbox, edit
    let resp = engine.execute(Request::Snapshot {
        target: target.clone(),
        interactive: true,
        max_depth: 8,
        max_nodes: 100,
        diff: false,
    });
    assert!(resp.ok, "snapshot failed: {:?}", resp.error);
    let snap: Snapshot = serde_json::from_value(resp.data.unwrap()).unwrap();
    assert_eq!(snap.backend, "uia");

    let btn = snap
        .elements
        .iter()
        .find(|e| e.role == "button" && e.name == "Fire Action")
        .expect("Fire Action button");
    let chk = snap
        .elements
        .iter()
        .find(|e| e.role == "checkbox" && e.name == "Enable Flag")
        .expect("Enable Flag checkbox");
    let edit = snap
        .elements
        .iter()
        .find(|e| e.role == "edit")
        .expect("Edit control");
    assert_eq!(chk.checked, Some(false));

    // 3. Headless Tier-1 UIA Invoke on button (no focus steal!)
    let click_resp = engine.execute(Request::Click {
        ref_id: Some(btn.id.clone()),
        x: None,
        y: None,
        target: target.clone(),
        mode: InputMode::Uia,
        button: MouseButton::Left,
        double: false,
        focus: false,
        force: false,
    });
    assert!(click_resp.ok, "click failed: {:?}", click_resp.error);
    let click_res: ActionResult = serde_json::from_value(click_resp.data.unwrap()).unwrap();
    assert_eq!(click_res.tier, "uia:invoke");
    thread::sleep(Duration::from_millis(50));
    assert_eq!(BTN_CLICKS.load(Ordering::SeqCst), 1);

    // 4. Headless Tier-1 UIA Toggle on checkbox + diff verification
    let toggle_resp = engine.execute(Request::Click {
        ref_id: Some(chk.id.clone()),
        x: None,
        y: None,
        target: target.clone(),
        mode: InputMode::Uia,
        button: MouseButton::Left,
        double: false,
        focus: false,
        force: false,
    });
    assert!(toggle_resp.ok);
    let toggle_res: ActionResult = serde_json::from_value(toggle_resp.data.unwrap()).unwrap();
    assert_eq!(toggle_res.tier, "uia:toggle");

    // 5. Headless Tier-1 UIA ValuePattern::SetValue on edit
    let type_resp = engine.execute(Request::Type {
        ref_id: Some(edit.id.clone()),
        text: "skydive-ok".to_string(),
        target: target.clone(),
        mode: InputMode::Uia,
        clear: true,
        enter: false,
        focus: false,
        force: false,
    });
    assert!(type_resp.ok, "type failed: {:?}", type_resp.error);
    let type_res: ActionResult = serde_json::from_value(type_resp.data.unwrap()).unwrap();
    assert_eq!(type_res.tier, "uia:value");
    assert_eq!(fix.edit_text(), "skydive-ok");

    // 6. Snapshot --diff detects checkbox + edit changes
    let diff_resp = engine.execute(Request::Snapshot {
        target: target.clone(),
        interactive: true,
        max_depth: 8,
        max_nodes: 100,
        diff: true,
    });
    assert!(diff_resp.ok);
    let snap2: Snapshot = serde_json::from_value(diff_resp.data.unwrap()).unwrap();
    let diff = snap2.diff.expect("diff present");
    assert!(
        diff.changed.iter().any(|c| c.field == "checked" && c.after == "Some(true)"),
        "expected checkbox diff in {:?}",
        diff.changed
    );

    // 7. Background PrintWindow capture + Set-of-Mark PNG
    let shot_path = std::env::temp_dir().join(format!("winctl_live_som_{}.png", std::process::id()));
    let shot_resp = engine.execute(Request::Shot {
        target: target.clone(),
        out: shot_path.to_string_lossy().to_string(),
        screen: false,
        max_dim: 1280,
        som: true,
    });
    assert!(shot_resp.ok, "shot failed: {:?}", shot_resp.error);
    let shot_res: ShotResult = serde_json::from_value(shot_resp.data.unwrap()).unwrap();
    assert!(shot_res.som_count >= 3, "expected >=3 SoM boxes, got {}", shot_res.som_count);
    let png_bytes = std::fs::read(&shot_path).unwrap();
    assert_eq!(&png_bytes[0..8], b"\x89PNG\r\n\x1a\n");
    let _ = std::fs::remove_file(&shot_path);

    // 8. Native C11 SetWinEventHook streaming detects live title change
    let (ev_tx, ev_rx) = mpsc::channel();
    let stream = engine
        .start_watch(
            WatchOptions {
                target: WindowTarget {
                    hwnd: Some(fix.hwnd),
                    pid: Some(std::process::id()),
                    ..Default::default()
                },
                event_mask: EventKind::Title.mask_bit(),
                debounce_ms: 0,
                ..Default::default()
            },
            move |ev| {
                let _ = ev_tx.send(ev);
            },
        )
        .expect("start_watch");

    let new_title = format!("WinCtl Renamed {}", std::process::id());
    fix.set_title(&new_title);

    let received = ev_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("expected live Title WinEvent from C pump");
    assert_eq!(received.kind, EventKind::Title);
    assert_eq!(received.hwnd, fix.hwnd);
    assert_eq!(received.title, new_title);
    stream.stop();

    // 9. Event-driven wait matches updated title quickly
    let w_start = Instant::now();
    let wait_resp = engine.execute(Request::Wait {
        target: target.clone(),
        text: Some("skydive-ok".to_string()),
        gone: None,
        title: None,
        ms: None,
        timeout_ms: 2000,
    });
    assert!(wait_resp.ok, "wait failed: {:?}", wait_resp.error);
    let wait_res: WaitResult = serde_json::from_value(wait_resp.data.unwrap()).unwrap();
    assert!(wait_res.matched);
    assert!(w_start.elapsed() < Duration::from_secs(2));

    // 10. Batch executes multiple steps in one round-trip
    let batch_resp = engine.execute(Request::Batch {
        steps: vec![
            Request::Ping,
            Request::Snapshot {
                target: target.clone(),
                interactive: true,
                max_depth: 8,
                max_nodes: 50,
                diff: false,
            },
        ],
        continue_on_error: false,
    });
    assert!(batch_resp.ok);
    let batch_res: BatchResult = serde_json::from_value(batch_resp.data.unwrap()).unwrap();
    assert!(batch_res.ok);
    assert_eq!(batch_res.completed, 2);

    // 11. Doctor reports healthy UIA + WinEvent
    let doc = engine.doctor(false);
    assert!(doc.ok);
    assert!(doc.uia_ok);
    assert!(doc.winevent_ok);
    assert!(doc.visible_windows >= 1);
}
