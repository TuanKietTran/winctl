use std::ffi::{CStr, CString, c_char};

use serde::{Deserialize, Serialize};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{
    DEVICE_STATE_ACTIVE, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator, eCapture, eConsole,
    eRender,
};
use windows::Win32::System::Com::StructuredStorage::PropVariantToStringAlloc;
use windows::Win32::System::Com::{
    CLSCTX_ALL, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
    CoTaskMemFree, CoUninitialize, STGM_READ,
};

use crate::error::{ErrorCode, Result, WinCtlError};
use crate::protocol::Rect;

/* ---------- C11 hw_native.c FFI bindings ---------- */

#[repr(C)]
struct RawDisplay {
    index: u32,
    device_name: [c_char; 64],
    description: [c_char; 256],
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    primary: i32,
    ddcci_supported: i32,
    brightness_min: u32,
    brightness_cur: u32,
    brightness_max: u32,
    contrast_cur: u32,
    lcd_supported: i32,
    lcd_brightness: u32,
    gamma_pct: u32,
}

#[repr(C)]
struct RawWifiIface {
    guid: [c_char; 64],
    description: [c_char; 256],
    state: [c_char; 32],
    ssid: [c_char; 64],
    bssid: [c_char; 32],
    phy: [c_char; 32],
    signal_pct: u32,
    rx_kbps: u32,
    tx_kbps: u32,
    channel_khz: u32,
    radio_sw_on: i32,
    radio_hw_on: i32,
}

#[repr(C)]
struct RawWifiNet {
    ssid: [c_char; 64],
    profile: [c_char; 128],
    signal_pct: u32,
    secured: i32,
    connected: i32,
    connectable: i32,
}

#[repr(C)]
struct RawNetAdapter {
    if_index: u32,
    name: [c_char; 128],
    description: [c_char; 256],
    kind: [c_char; 32],
    status: [c_char; 24],
    mac: [c_char; 32],
    ipv4: [c_char; 64],
    tx_mbps: u64,
    rx_mbps: u64,
    in_bytes: u64,
    out_bytes: u64,
    mtu: u32,
}

extern "C" {
    fn winctl_hw_displays_list(out: *mut RawDisplay, cap: u32) -> u32;
    fn winctl_hw_display_set_brightness(
        index: u32,
        level: u32,
        method: i32,
        out_applied: *mut i32,
    ) -> i32;
    fn winctl_hw_display_vcp_get(
        index: u32,
        code: u8,
        out_cur: *mut u32,
        out_max: *mut u32,
    ) -> i32;
    fn winctl_hw_display_vcp_set(index: u32, code: u8, val: u32) -> i32;

    fn winctl_hw_wifi_status(out: *mut RawWifiIface, cap: u32) -> u32;
    fn winctl_hw_wifi_networks(out: *mut RawWifiNet, cap: u32, trigger_scan: i32) -> u32;
    fn winctl_hw_wifi_connect(profile_utf8: *const c_char) -> i32;
    fn winctl_hw_wifi_disconnect() -> i32;
    fn winctl_hw_wifi_radio(enable: i32) -> i32;

    fn winctl_hw_net_list(out: *mut RawNetAdapter, cap: u32, include_loopback: i32) -> u32;
    fn winctl_hw_net_set_device_state(desc_substr_utf8: *const c_char, enable: i32) -> i32;
}

fn cbuf_to_string(buf: &[c_char]) -> String {
    unsafe { CStr::from_ptr(buf.as_ptr()).to_string_lossy().to_string() }
}

/* ---------- Public Hardware Models ---------- */

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AudioEndpoint {
    pub id: String,
    pub name: String,
    pub flow: String,
    pub default: bool,
    pub volume_pct: u32,
    pub volume_db: f32,
    pub muted: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DisplayInfo {
    pub index: u32,
    pub device_name: String,
    pub description: String,
    pub rect: Rect,
    pub primary: bool,
    pub ddcci_supported: bool,
    pub brightness_pct: u32,
    pub brightness_min: u32,
    pub brightness_max: u32,
    pub contrast_cur: u32,
    pub lcd_supported: bool,
    pub lcd_brightness: u32,
    pub gamma_pct: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrightnessSetResult {
    pub index: u32,
    pub level: u32,
    pub method: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VcpValue {
    pub index: u32,
    pub code: u8,
    pub current: u32,
    pub max: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WifiInterface {
    pub guid: String,
    pub description: String,
    pub state: String,
    pub ssid: String,
    pub bssid: String,
    pub phy: String,
    pub signal_pct: u32,
    pub rx_kbps: u32,
    pub tx_kbps: u32,
    pub channel: u32,
    pub radio_sw_on: Option<bool>,
    pub radio_hw_on: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WifiNetwork {
    pub ssid: String,
    pub profile: String,
    pub signal_pct: u32,
    pub secured: bool,
    pub connected: bool,
    pub connectable: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NetAdapter {
    pub if_index: u32,
    pub name: String,
    pub description: String,
    pub kind: String,
    pub status: String,
    pub mac: String,
    pub ipv4: String,
    pub tx_mbps: u64,
    pub rx_mbps: u64,
    pub in_bytes: u64,
    pub out_bytes: u64,
    pub mtu: u32,
}

/* ---------- 1. Audio (WASAPI Core Audio COM) ---------- */

struct ComGuard(bool);
impl ComGuard {
    fn init() -> Self {
        let ok = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() };
        Self(ok)
    }
}
impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

unsafe fn endpoint_to_info(
    dev: &IMMDevice,
    flow: &str,
    default_id: &str,
) -> Result<AudioEndpoint> {
    let id_pwstr = dev.GetId()?;
    let id = id_pwstr.to_string().unwrap_or_default();
    CoTaskMemFree(Some(id_pwstr.0 as *const _));

    let name = match dev.OpenPropertyStore(STGM_READ) {
        Ok(store) => match store.GetValue(&PKEY_Device_FriendlyName) {
            Ok(pv) => match PropVariantToStringAlloc(&pv) {
                Ok(pw) => {
                    let s = pw.to_string().unwrap_or_default();
                    CoTaskMemFree(Some(pw.0 as *const _));
                    s
                }
                Err(_) => id.clone(),
            },
            Err(_) => id.clone(),
        },
        Err(_) => id.clone(),
    };

    let vol_ep: IAudioEndpointVolume = dev.Activate(CLSCTX_ALL, None)?;
    let scalar = vol_ep.GetMasterVolumeLevelScalar().unwrap_or(0.0);
    let db = vol_ep.GetMasterVolumeLevel().unwrap_or(0.0);
    let muted = vol_ep.GetMute().map(|b| b.as_bool()).unwrap_or(false);

    Ok(AudioEndpoint {
        default: id == default_id,
        id,
        name,
        flow: flow.to_string(),
        volume_pct: (scalar * 100.0).round().clamp(0.0, 100.0) as u32,
        volume_db: (db * 100.0).round() / 100.0,
        muted,
    })
}

pub fn audio_list(include_capture: bool) -> Result<Vec<AudioEndpoint>> {
    let _com = ComGuard::init();
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_INPROC_SERVER)?;
        let mut out = Vec::new();
        let flows: &[(&str, _)] = if include_capture {
            &[("render", eRender), ("capture", eCapture)]
        } else {
            &[("render", eRender)]
        };

        for &(flow_name, data_flow) in flows {
            let default_id = enumerator
                .GetDefaultAudioEndpoint(data_flow, eConsole)
                .ok()
                .and_then(|d| {
                    let p = d.GetId().ok()?;
                    let s = p.to_string().ok();
                    CoTaskMemFree(Some(p.0 as *const _));
                    s
                })
                .unwrap_or_default();

            if let Ok(coll) = enumerator.EnumAudioEndpoints(data_flow, DEVICE_STATE_ACTIVE) {
                let count = coll.GetCount().unwrap_or(0);
                for i in 0..count {
                    if let Ok(dev) = coll.Item(i) {
                        if let Ok(info) = endpoint_to_info(&dev, flow_name, &default_id) {
                            out.push(info);
                        }
                    }
                }
            }
        }
        Ok(out)
    }
}

unsafe fn find_audio_device(
    enumerator: &IMMDeviceEnumerator,
    device_filter: Option<&str>,
    capture: bool,
) -> Result<IMMDevice> {
    let flow = if capture { eCapture } else { eRender };
    let Some(needle) = device_filter.filter(|s| !s.trim().is_empty()) else {
        return enumerator
            .GetDefaultAudioEndpoint(flow, eConsole)
            .map_err(|e| WinCtlError::not_found(format!("no default audio endpoint: {e}")));
    };
    let needle_l = needle.to_ascii_lowercase();
    let coll = enumerator.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE)?;
    let count = coll.GetCount()?;
    for i in 0..count {
        let dev = coll.Item(i)?;
        if let Ok(info) = endpoint_to_info(&dev, if capture { "capture" } else { "render" }, "") {
            if info.name.to_ascii_lowercase().contains(&needle_l)
                || info.id.eq_ignore_ascii_case(needle)
            {
                return Ok(dev);
            }
        }
    }
    Err(WinCtlError::not_found(format!(
        "audio endpoint matching '{needle}' not found"
    )))
}

pub fn audio_set_volume(
    level_pct: u32,
    device_filter: Option<&str>,
    capture: bool,
) -> Result<AudioEndpoint> {
    let _com = ComGuard::init();
    let clamped = level_pct.min(100);
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_INPROC_SERVER)?;
        let dev = find_audio_device(&enumerator, device_filter, capture)?;
        let vol: IAudioEndpointVolume = dev.Activate(CLSCTX_ALL, None)?;
        vol.SetMasterVolumeLevelScalar(clamped as f32 / 100.0, std::ptr::null())?;
        let def_id = enumerator
            .GetDefaultAudioEndpoint(if capture { eCapture } else { eRender }, eConsole)
            .ok()
            .and_then(|d| {
                let p = d.GetId().ok()?;
                let s = p.to_string().ok();
                CoTaskMemFree(Some(p.0 as *const _));
                s
            })
            .unwrap_or_default();
        endpoint_to_info(&dev, if capture { "capture" } else { "render" }, &def_id)
    }
}

pub fn audio_set_mute(
    mode: &str,
    device_filter: Option<&str>,
    capture: bool,
) -> Result<AudioEndpoint> {
    let _com = ComGuard::init();
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_INPROC_SERVER)?;
        let dev = find_audio_device(&enumerator, device_filter, capture)?;
        let vol: IAudioEndpointVolume = dev.Activate(CLSCTX_ALL, None)?;
        let target = match mode.to_ascii_lowercase().as_str() {
            "on" | "true" | "1" | "mute" => true,
            "off" | "false" | "0" | "unmute" => false,
            "toggle" => !vol.GetMute().map(|b| b.as_bool()).unwrap_or(false),
            _ => return Err(WinCtlError::invalid("mute mode must be on, off, or toggle")),
        };
        vol.SetMute(target, std::ptr::null())?;
        let def_id = enumerator
            .GetDefaultAudioEndpoint(if capture { eCapture } else { eRender }, eConsole)
            .ok()
            .and_then(|d| {
                let p = d.GetId().ok()?;
                let s = p.to_string().ok();
                CoTaskMemFree(Some(p.0 as *const _));
                s
            })
            .unwrap_or_default();
        endpoint_to_info(&dev, if capture { "capture" } else { "render" }, &def_id)
    }
}

/* ---------- 2. Displays & Brightness ---------- */

pub fn display_list() -> Vec<DisplayInfo> {
    let mut raw: Vec<RawDisplay> = (0..16)
        .map(|_| unsafe { std::mem::zeroed::<RawDisplay>() })
        .collect();
    let n = unsafe { winctl_hw_displays_list(raw.as_mut_ptr(), raw.len() as u32) } as usize;
    raw.into_iter()
        .take(n)
        .map(|r| {
            let brightness_pct = if r.ddcci_supported != 0 && r.brightness_max > r.brightness_min {
                (((r.brightness_cur.saturating_sub(r.brightness_min)) as f64
                    / (r.brightness_max - r.brightness_min) as f64)
                    * 100.0)
                    .round() as u32
            } else if r.lcd_supported != 0 {
                r.lcd_brightness
            } else {
                r.gamma_pct
            };
            DisplayInfo {
                index: r.index,
                device_name: cbuf_to_string(&r.device_name),
                description: cbuf_to_string(&r.description),
                rect: Rect {
                    x: r.x,
                    y: r.y,
                    w: r.w,
                    h: r.h,
                },
                primary: r.primary != 0,
                ddcci_supported: r.ddcci_supported != 0,
                brightness_pct,
                brightness_min: r.brightness_min,
                brightness_max: r.brightness_max,
                contrast_cur: r.contrast_cur,
                lcd_supported: r.lcd_supported != 0,
                lcd_brightness: r.lcd_brightness,
                gamma_pct: r.gamma_pct,
            }
        })
        .collect()
}

pub fn display_set_brightness(
    index: u32,
    level: u32,
    method: &str,
) -> Result<BrightnessSetResult> {
    let m = match method.to_ascii_lowercase().as_str() {
        "" | "auto" => 0,
        "ddcci" | "ddc" => 1,
        "lcd" | "ioctl" => 2,
        "gamma" | "lut" => 3,
        _ => return Err(WinCtlError::invalid("method must be auto, ddcci, lcd, or gamma")),
    };
    let mut applied = 0i32;
    let ok = unsafe { winctl_hw_display_set_brightness(index, level.min(100), m, &mut applied) };
    if ok == 0 {
        return Err(WinCtlError::new(
            ErrorCode::Unsupported,
            format!("failed to set brightness on display {index} using method '{method}'"),
        ));
    }
    let applied_name = match applied {
        1 => "ddcci",
        2 => "lcd_ioctl",
        3 => "gamma_lut",
        _ => "unknown",
    };
    Ok(BrightnessSetResult {
        index,
        level: level.min(100),
        method: applied_name.to_string(),
    })
}

pub fn display_vcp_get(index: u32, code: u8) -> Result<VcpValue> {
    let mut cur = 0u32;
    let mut max = 0u32;
    let ok = unsafe { winctl_hw_display_vcp_get(index, code, &mut cur, &mut max) };
    if ok == 0 {
        return Err(WinCtlError::new(
            ErrorCode::Unsupported,
            format!("DDC/CI VCP get 0x{code:02X} unsupported on display {index}"),
        ));
    }
    Ok(VcpValue {
        index,
        code,
        current: cur,
        max,
    })
}

pub fn display_vcp_set(index: u32, code: u8, val: u32) -> Result<VcpValue> {
    let ok = unsafe { winctl_hw_display_vcp_set(index, code, val) };
    if ok == 0 {
        return Err(WinCtlError::new(
            ErrorCode::Unsupported,
            format!("DDC/CI VCP set 0x{code:02X}={val} unsupported on display {index}"),
        ));
    }
    Ok(VcpValue {
        index,
        code,
        current: val,
        max: 0,
    })
}

/* ---------- 3. Wi-Fi (Native WLAN API) ---------- */

pub fn wifi_status() -> Vec<WifiInterface> {
    let mut raw: Vec<RawWifiIface> = (0..8)
        .map(|_| unsafe { std::mem::zeroed::<RawWifiIface>() })
        .collect();
    let n = unsafe { winctl_hw_wifi_status(raw.as_mut_ptr(), raw.len() as u32) } as usize;
    raw.into_iter()
        .take(n)
        .map(|r| WifiInterface {
            guid: cbuf_to_string(&r.guid),
            description: cbuf_to_string(&r.description),
            state: cbuf_to_string(&r.state),
            ssid: cbuf_to_string(&r.ssid),
            bssid: cbuf_to_string(&r.bssid),
            phy: cbuf_to_string(&r.phy),
            signal_pct: r.signal_pct,
            rx_kbps: r.rx_kbps,
            tx_kbps: r.tx_kbps,
            channel: r.channel_khz,
            radio_sw_on: if r.radio_sw_on < 0 {
                None
            } else {
                Some(r.radio_sw_on != 0)
            },
            radio_hw_on: if r.radio_hw_on < 0 {
                None
            } else {
                Some(r.radio_hw_on != 0)
            },
        })
        .collect()
}

pub fn wifi_networks(scan: bool) -> Vec<WifiNetwork> {
    let mut raw: Vec<RawWifiNet> = (0..64)
        .map(|_| unsafe { std::mem::zeroed::<RawWifiNet>() })
        .collect();
    let n = unsafe {
        winctl_hw_wifi_networks(raw.as_mut_ptr(), raw.len() as u32, if scan { 1 } else { 0 })
    } as usize;
    raw.into_iter()
        .take(n)
        .map(|r| WifiNetwork {
            ssid: cbuf_to_string(&r.ssid),
            profile: cbuf_to_string(&r.profile),
            signal_pct: r.signal_pct,
            secured: r.secured != 0,
            connected: r.connected != 0,
            connectable: r.connectable != 0,
        })
        .collect()
}

fn map_win32_hw_err(code: i32, action: &str) -> Result<()> {
    match code {
        0 => Ok(()),
        5 => Err(WinCtlError::new(
            ErrorCode::ElevationMismatch,
            format!("{action} denied (ERROR_ACCESS_DENIED); run elevated"),
        )),
        1168 => Err(WinCtlError::not_found(format!("{action}: target not found"))),
        c => Err(WinCtlError::win32(format!("{action} failed (win32 error {c})"))),
    }
}

pub fn wifi_connect(profile: &str) -> Result<()> {
    let cs = CString::new(profile).map_err(|_| WinCtlError::invalid("invalid profile name"))?;
    let rc = unsafe { winctl_hw_wifi_connect(cs.as_ptr()) };
    map_win32_hw_err(rc, &format!("wifi connect '{profile}'"))
}

pub fn wifi_disconnect() -> Result<()> {
    let rc = unsafe { winctl_hw_wifi_disconnect() };
    map_win32_hw_err(rc, "wifi disconnect")
}

pub fn wifi_set_radio(enable: bool) -> Result<()> {
    let rc = unsafe { winctl_hw_wifi_radio(if enable { 1 } else { 0 }) };
    map_win32_hw_err(rc, if enable { "wifi radio on" } else { "wifi radio off" })
}

/* ---------- 4. Ethernet / Network Adapters ---------- */

pub fn net_list(include_loopback: bool) -> Vec<NetAdapter> {
    let mut raw: Vec<RawNetAdapter> = (0..64)
        .map(|_| unsafe { std::mem::zeroed::<RawNetAdapter>() })
        .collect();
    let n = unsafe {
        winctl_hw_net_list(
            raw.as_mut_ptr(),
            raw.len() as u32,
            if include_loopback { 1 } else { 0 },
        )
    } as usize;
    raw.into_iter()
        .take(n)
        .map(|r| NetAdapter {
            if_index: r.if_index,
            name: cbuf_to_string(&r.name),
            description: cbuf_to_string(&r.description),
            kind: cbuf_to_string(&r.kind),
            status: cbuf_to_string(&r.status),
            mac: cbuf_to_string(&r.mac),
            ipv4: cbuf_to_string(&r.ipv4),
            tx_mbps: r.tx_mbps,
            rx_mbps: r.rx_mbps,
            in_bytes: r.in_bytes,
            out_bytes: r.out_bytes,
            mtu: r.mtu,
        })
        .collect()
}

pub fn net_set_state(name_or_desc: &str, enable: bool) -> Result<String> {
    // Resolve adapter friendly name -> hardware description for SetupAPI lookup
    let adapters = net_list(false);
    let needle_l = name_or_desc.to_ascii_lowercase();
    let target_desc = adapters
        .iter()
        .find(|a| {
            a.name.eq_ignore_ascii_case(name_or_desc)
                || a.name.to_ascii_lowercase().contains(&needle_l)
                || a.description.to_ascii_lowercase().contains(&needle_l)
        })
        .map(|a| a.description.clone())
        .unwrap_or_else(|| name_or_desc.to_string());

    let cs = CString::new(target_desc.clone())
        .map_err(|_| WinCtlError::invalid("invalid adapter name"))?;
    let rc = unsafe { winctl_hw_net_set_device_state(cs.as_ptr(), if enable { 1 } else { 0 }) };
    map_win32_hw_err(
        rc,
        &format!(
            "net {} '{}'",
            if enable { "enable" } else { "disable" },
            target_desc
        ),
    )?;
    Ok(target_desc)
}
