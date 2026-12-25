use winctl_core::capture::{
    RgbaImage, downscale_if_needed, draw_som_overlay, fingerprint_delta_pct, is_near_uniform,
    luminance_fingerprint, save_png,
};
use winctl_core::input::{normalize_virtual_coords, parse_key_chord};
use winctl_core::protocol::{ElementInfo, EventKind, Rect, Snapshot, WindowInfo};
use winctl_core::uia::compute_diff;
use winctl_core::win32::{detect_framework, parse_hwnd};

#[test]
fn virtual_coords_primary_and_negative_monitor() {
    let primary = Rect {
        x: 0,
        y: 0,
        w: 1920,
        h: 1080,
    };
    assert_eq!(normalize_virtual_coords(0, 0, primary), (0, 0));
    assert_eq!(normalize_virtual_coords(1919, 1079, primary), (65535, 65535));

    // Secondary monitor positioned left of primary (-1920..1920 => width 3840)
    let dual = Rect {
        x: -1920,
        y: 0,
        w: 3840,
        h: 1080,
    };
    assert_eq!(normalize_virtual_coords(-1920, 0, dual), (0, 0));
    let (mid_x, _) = normalize_virtual_coords(0, 540, dual);
    assert!((mid_x - 32768).abs() <= 20);
}

#[test]
fn key_chord_parsing() {
    assert_eq!(parse_key_chord("ctrl+s").unwrap().len(), 2);
    assert_eq!(parse_key_chord("ctrl+shift+p").unwrap().len(), 3);
    assert_eq!(parse_key_chord("alt+f4").unwrap().len(), 2);
    assert_eq!(parse_key_chord("enter").unwrap().len(), 1);
    assert!(parse_key_chord("").is_err());
    assert!(parse_key_chord("ctrl+boguskey").is_err());
}

#[test]
fn hwnd_and_framework_helpers() {
    assert_eq!(parse_hwnd("0x001A0B2C").unwrap(), 0x001A_0B2C);
    assert_eq!(parse_hwnd("12345").unwrap(), 12345);
    assert!(parse_hwnd("0xZZZ").is_err());

    assert_eq!(detect_framework("Chrome_WidgetWin_1", "brave.exe"), "chromium-browser");
    assert_eq!(detect_framework("Chrome_WidgetWin_1", "Code.exe"), "electron-chromium");
    assert_eq!(detect_framework("MozillaWindowClass", "zen.exe"), "gecko-browser");
    assert_eq!(detect_framework("HwndWrapper[App;;123]", "App.exe"), "wpf");
    assert_eq!(detect_framework("Notepad", "notepad.exe"), "win32");
}

#[test]
fn event_kind_names_and_unique_masks() {
    let all = [
        ("foreground", EventKind::Foreground),
        ("focus", EventKind::Focus),
        ("create", EventKind::Create),
        ("destroy", EventKind::Destroy),
        ("show", EventKind::Show),
        ("hide", EventKind::Hide),
        ("title", EventKind::Title),
        ("value", EventKind::Value),
        ("move_size", EventKind::MoveSize),
        ("minimize", EventKind::Minimize),
        ("restore", EventKind::Restore),
        ("frame", EventKind::Frame),
        ("cdp", EventKind::Cdp),
    ];
    let mut combined = 0u32;
    for (name, expected) in all {
        assert_eq!(EventKind::parse_name(name), Some(expected));
        let bit = expected.mask_bit();
        assert_eq!(combined & bit, 0, "duplicate mask bit for {name}");
        combined |= bit;
    }
    assert_eq!(EventKind::parse_name("nope"), None);
}

#[test]
fn snapshot_diff_detects_add_change_remove() {
    let make_el = |id: &str, aid: &str, val: Option<&str>, checked: Option<bool>| ElementInfo {
        id: id.to_string(),
        role: "edit".to_string(),
        name: "Field".to_string(),
        automation_id: aid.to_string(),
        value: val.map(String::from),
        checked,
        selected: None,
        enabled: true,
        offscreen: false,
        rect: Rect { x: 10, y: 10, w: 100, h: 24 },
        depth: 1,
        actions: vec!["value".to_string()],
        runtime_id: Vec::new(),
        backend_node_id: None,
    };

    let prev = Snapshot {
        snapshot_id: "s1".to_string(),
        backend: "uia".to_string(),
        window: WindowInfo {
            hwnd: 1,
            hwnd_hex: "0x1".to_string(),
            pid: 1,
            exe: "app.exe".to_string(),
            title: "App".to_string(),
            class_name: "Test".to_string(),
            framework: "win32".to_string(),
            rect: Rect { x: 0, y: 0, w: 400, h: 300 },
            active: true,
            minimized: false,
            elevated: false,
        },
        elapsed_ms: 10,
        total_nodes: 2,
        truncated: false,
        elements: vec![
            make_el("e1", "input1", Some("old"), None),
            make_el("e2", "removed1", None, Some(false)),
        ],
        diff: None,
    };

    let cur = vec![
        make_el("e1", "input1", Some("new"), None),
        make_el("e2", "added1", Some("hi"), None),
    ];

    let d = compute_diff(&prev, &cur);
    assert_eq!(d.previous_id, "s1");
    assert_eq!(d.added.len(), 1);
    assert_eq!(d.added[0].automation_id, "added1");
    assert_eq!(d.changed.len(), 1);
    assert_eq!(d.changed[0].field, "value");
    assert_eq!(d.changed[0].before, "old");
    assert_eq!(d.changed[0].after, "new");
    assert_eq!(d.removed_count, 1);
}

#[test]
fn image_uniform_downscale_som_and_fingerprint() {
    let uniform = RgbaImage {
        width: 64,
        height: 64,
        data: vec![128u8; 64 * 64 * 4],
    };
    assert!(is_near_uniform(&uniform));

    let mut varied = RgbaImage {
        width: 400,
        height: 200,
        data: vec![30u8; 400 * 200 * 4],
    };
    for y in 0..200 {
        for x in 0..400 {
            let idx = (y * 400 + x) * 4;
            varied.data[idx] = (x % 256) as u8;
            varied.data[idx + 1] = (y % 256) as u8;
            varied.data[idx + 2] = 200;
            varied.data[idx + 3] = 255;
        }
    }
    assert!(!is_near_uniform(&varied));

    let fp1 = luminance_fingerprint(&varied);
    assert_eq!(fingerprint_delta_pct(&fp1, &fp1), 0.0);

    let (mut scaled, scale) = downscale_if_needed(varied, 200);
    assert_eq!(scaled.width, 200);
    assert_eq!(scaled.height, 100);
    assert!((scale - 0.5).abs() < 1e-6);

    let elem = ElementInfo {
        id: "e1".to_string(),
        role: "button".to_string(),
        name: "OK".to_string(),
        automation_id: String::new(),
        value: None,
        checked: None,
        selected: None,
        enabled: true,
        offscreen: false,
        rect: Rect { x: 40, y: 40, w: 120, h: 40 },
        depth: 1,
        actions: vec!["invoke".to_string()],
        runtime_id: Vec::new(),
        backend_node_id: None,
    };
    let drawn = draw_som_overlay(&mut scaled, (0, 0), scale, &[elem]);
    assert_eq!(drawn, 1);

    let out = std::env::temp_dir().join(format!("winctl_unit_som_{}.png", std::process::id()));
    save_png(&scaled, &out).unwrap();
    let bytes = std::fs::read(&out).unwrap();
    assert_eq!(&bytes[0..8], b"\x89PNG\r\n\x1a\n");
    let _ = std::fs::remove_file(&out);
}
