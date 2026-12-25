#define WIN32_LEAN_AND_MEAN
#include <winsock2.h>
#include <ws2tcpip.h>
#include <windows.h>
#include <winioctl.h>
#include <highlevelmonitorconfigurationapi.h>
#include <lowlevelmonitorconfigurationapi.h>
#include <physicalmonitorenumerationapi.h>
#include <wlanapi.h>
#include <iphlpapi.h>
#include <netioapi.h>
#include <setupapi.h>
#include <devguid.h>

#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

/* ---------- Shared helpers ---------- */

static void wide_to_utf8(const wchar_t* src, char* dst, size_t dst_cap) {
    if (!dst || dst_cap == 0) return;
    dst[0] = '\0';
    if (!src) return;
    int n = WideCharToMultiByte(CP_UTF8, 0, src, -1, dst, (int)dst_cap, NULL, NULL);
    if (n <= 0) {
        dst[0] = '\0';
    }
}

static void utf8_to_wide(const char* src, wchar_t* dst, size_t dst_cap) {
    if (!dst || dst_cap == 0) return;
    dst[0] = L'\0';
    if (!src) return;
    int n = MultiByteToWideChar(CP_UTF8, 0, src, -1, dst, (int)dst_cap);
    if (n <= 0) {
        dst[0] = L'\0';
    }
}

/* ============================================================================
 * 1. DISPLAY BRIGHTNESS & MONITOR FIRMWARE (DDC/CI + \\.\LCD IOCTL + GAMMA)
 * ============================================================================ */

#ifndef IOCTL_VIDEO_QUERY_DISPLAY_BRIGHTNESS
#define IOCTL_VIDEO_QUERY_DISPLAY_BRIGHTNESS CTL_CODE(FILE_DEVICE_VIDEO, 0x126, METHOD_BUFFERED, FILE_ANY_ACCESS)
#define IOCTL_VIDEO_SET_DISPLAY_BRIGHTNESS   CTL_CODE(FILE_DEVICE_VIDEO, 0x127, METHOD_BUFFERED, FILE_ANY_ACCESS)
#endif

typedef struct lcd_brightness_t {
    UCHAR policy;
    UCHAR ac_brightness;
    UCHAR dc_brightness;
} lcd_brightness_t;

typedef struct winctl_hw_display {
    uint32_t index;
    char     device_name[64];
    char     description[256];
    int32_t  x, y, w, h;
    int32_t  primary;
    int32_t  ddcci_supported;
    uint32_t brightness_min;
    uint32_t brightness_cur;
    uint32_t brightness_max;
    uint32_t contrast_cur;
    int32_t  lcd_supported;
    uint32_t lcd_brightness;
    uint32_t gamma_pct;
} winctl_hw_display_t;

typedef struct mon_enum_ctx {
    winctl_hw_display_t* out;
    uint32_t             cap;
    uint32_t             count;
} mon_enum_ctx_t;

static int query_lcd_brightness(uint32_t* out_pct) {
    HANDLE h = CreateFileW(L"\\\\.\\LCD", GENERIC_READ, FILE_SHARE_READ | FILE_SHARE_WRITE,
                           NULL, OPEN_EXISTING, 0, NULL);
    if (h == INVALID_HANDLE_VALUE) return 0;
    lcd_brightness_t lb;
    memset(&lb, 0, sizeof(lb));
    DWORD ret = 0;
    BOOL ok = DeviceIoControl(h, IOCTL_VIDEO_QUERY_DISPLAY_BRIGHTNESS,
                              NULL, 0, &lb, sizeof(lb), &ret, NULL);
    CloseHandle(h);
    if (!ok) return 0;
    *out_pct = lb.ac_brightness;
    return 1;
}

static int set_lcd_brightness(uint32_t pct) {
    HANDLE h = CreateFileW(L"\\\\.\\LCD", GENERIC_READ | GENERIC_WRITE,
                           FILE_SHARE_READ | FILE_SHARE_WRITE, NULL, OPEN_EXISTING, 0, NULL);
    if (h == INVALID_HANDLE_VALUE) return 0;
    lcd_brightness_t lb;
    lb.policy = 3; /* AC + DC */
    lb.ac_brightness = (UCHAR)(pct > 100 ? 100 : pct);
    lb.dc_brightness = lb.ac_brightness;
    DWORD ret = 0;
    BOOL ok = DeviceIoControl(h, IOCTL_VIDEO_SET_DISPLAY_BRIGHTNESS,
                              &lb, sizeof(lb), NULL, 0, &ret, NULL);
    CloseHandle(h);
    return ok ? 1 : 0;
}

static uint32_t read_gamma_pct(const wchar_t* device_name) {
    HDC hdc = CreateDCW(L"DISPLAY", device_name, NULL, NULL);
    if (!hdc) return 100;
    WORD ramp[3][256];
    uint32_t pct = 100;
    if (GetDeviceGammaRamp(hdc, ramp)) {
        /* Ratio of top entry to full scale (65280) */
        double ratio = (double)ramp[0][255] / 65280.0;
        if (ratio < 0.0) ratio = 0.0;
        if (ratio > 1.0) ratio = 1.0;
        pct = (uint32_t)(ratio * 100.0 + 0.5);
    }
    DeleteDC(hdc);
    return pct;
}

static int write_gamma_pct(const wchar_t* device_name, uint32_t pct) {
    if (pct < 10) pct = 10; /* never black out display completely */
    if (pct > 100) pct = 100;
    HDC hdc = CreateDCW(L"DISPLAY", device_name, NULL, NULL);
    if (!hdc) return 0;
    WORD ramp[3][256];
    double scale = (double)pct / 100.0;
    for (int i = 0; i < 256; i++) {
        int val = (int)((double)(i * 256) * scale + 0.5);
        if (val > 65535) val = 65535;
        ramp[0][i] = (WORD)val;
        ramp[1][i] = (WORD)val;
        ramp[2][i] = (WORD)val;
    }
    BOOL ok = SetDeviceGammaRamp(hdc, ramp);
    DeleteDC(hdc);
    return ok ? 1 : 0;
}

static BOOL CALLBACK monitor_enum_proc(HMONITOR hmon, HDC hdc, LPRECT lprc, LPARAM lparam) {
    (void)hdc;
    (void)lprc;
    mon_enum_ctx_t* ctx = (mon_enum_ctx_t*)lparam;
    if (ctx->count >= ctx->cap) return FALSE;

    MONITORINFOEXW mi;
    memset(&mi, 0, sizeof(mi));
    mi.cbSize = sizeof(mi);
    if (!GetMonitorInfoW(hmon, (MONITORINFO*)&mi)) return TRUE;

    winctl_hw_display_t* d = &ctx->out[ctx->count];
    memset(d, 0, sizeof(*d));
    d->index = ctx->count;
    wide_to_utf8(mi.szDevice, d->device_name, sizeof(d->device_name));
    d->x = mi.rcMonitor.left;
    d->y = mi.rcMonitor.top;
    d->w = mi.rcMonitor.right - mi.rcMonitor.left;
    d->h = mi.rcMonitor.bottom - mi.rcMonitor.top;
    d->primary = (mi.dwFlags & MONITORINFOF_PRIMARY) ? 1 : 0;
    d->gamma_pct = read_gamma_pct(mi.szDevice);

    uint32_t lcd_val = 0;
    if (d->primary && query_lcd_brightness(&lcd_val)) {
        d->lcd_supported = 1;
        d->lcd_brightness = lcd_val;
    }

    DWORD num_phys = 0;
    if (GetNumberOfPhysicalMonitorsFromHMONITOR(hmon, &num_phys) && num_phys > 0) {
        PHYSICAL_MONITOR* pms = (PHYSICAL_MONITOR*)calloc(num_phys, sizeof(PHYSICAL_MONITOR));
        if (pms) {
            if (GetPhysicalMonitorsFromHMONITOR(hmon, num_phys, pms)) {
                wide_to_utf8(pms[0].szPhysicalMonitorDescription, d->description, sizeof(d->description));
                DWORD bmin = 0, bcur = 0, bmax = 0;
                if (GetMonitorBrightness(pms[0].hPhysicalMonitor, &bmin, &bcur, &bmax)) {
                    d->ddcci_supported = 1;
                    d->brightness_min = bmin;
                    d->brightness_cur = bcur;
                    d->brightness_max = bmax;
                } else {
                    /* Fallback: try raw VCP 0x10 luminance directly */
                    DWORD cur = 0, max = 0;
                    if (GetVCPFeatureAndVCPFeatureReply(pms[0].hPhysicalMonitor, 0x10, NULL, &cur, &max)) {
                        d->ddcci_supported = 1;
                        d->brightness_min = 0;
                        d->brightness_cur = cur;
                        d->brightness_max = max ? max : 100;
                    }
                }
                DWORD cmin = 0, ccur = 0, cmax = 0;
                if (GetMonitorContrast(pms[0].hPhysicalMonitor, &cmin, &ccur, &cmax)) {
                    d->contrast_cur = ccur;
                }
                DestroyPhysicalMonitors(num_phys, pms);
            }
            free(pms);
        }
    }

    ctx->count++;
    return TRUE;
}

uint32_t winctl_hw_displays_list(winctl_hw_display_t* out, uint32_t cap) {
    if (!out || cap == 0) return 0;
    mon_enum_ctx_t ctx = { out, cap, 0 };
    EnumDisplayMonitors(NULL, NULL, monitor_enum_proc, (LPARAM)&ctx);
    return ctx.count;
}

typedef struct mon_set_ctx {
    uint32_t target_index;
    uint32_t current_index;
    uint32_t level;
    int32_t  method; /* 0=auto, 1=ddcci, 2=lcd, 3=gamma */
    int32_t  applied_method;
    int32_t  ok;
} mon_set_ctx_t;

static BOOL CALLBACK monitor_set_proc(HMONITOR hmon, HDC hdc, LPRECT lprc, LPARAM lparam) {
    (void)hdc;
    (void)lprc;
    mon_set_ctx_t* ctx = (mon_set_ctx_t*)lparam;
    uint32_t idx = ctx->current_index++;
    if (idx != ctx->target_index) return TRUE;

    MONITORINFOEXW mi;
    memset(&mi, 0, sizeof(mi));
    mi.cbSize = sizeof(mi);
    if (!GetMonitorInfoW(hmon, (MONITORINFO*)&mi)) return FALSE;

    uint32_t lvl = ctx->level > 100 ? 100 : ctx->level;

    /* Tier 1: DDC/CI monitor firmware */
    if (ctx->method == 0 || ctx->method == 1) {
        DWORD num_phys = 0;
        if (GetNumberOfPhysicalMonitorsFromHMONITOR(hmon, &num_phys) && num_phys > 0) {
            PHYSICAL_MONITOR* pms = (PHYSICAL_MONITOR*)calloc(num_phys, sizeof(PHYSICAL_MONITOR));
            if (pms) {
                if (GetPhysicalMonitorsFromHMONITOR(hmon, num_phys, pms)) {
                    DWORD bmin = 0, bcur = 0, bmax = 100;
                    BOOL got = GetMonitorBrightness(pms[0].hPhysicalMonitor, &bmin, &bcur, &bmax);
                    DWORD scaled = got && bmax > bmin
                        ? bmin + (DWORD)(((double)lvl / 100.0) * (double)(bmax - bmin) + 0.5)
                        : lvl;
                    if (SetMonitorBrightness(pms[0].hPhysicalMonitor, scaled) ||
                        SetVCPFeature(pms[0].hPhysicalMonitor, 0x10, scaled)) {
                        ctx->ok = 1;
                        ctx->applied_method = 1;
                    }
                    DestroyPhysicalMonitors(num_phys, pms);
                }
                free(pms);
            }
        }
        if (ctx->ok || ctx->method == 1) return FALSE;
    }

    /* Tier 2: Laptop \\.\LCD kernel IOCTL */
    if (ctx->method == 0 || ctx->method == 2) {
        if (set_lcd_brightness(lvl)) {
            ctx->ok = 1;
            ctx->applied_method = 2;
            return FALSE;
        }
        if (ctx->method == 2) return FALSE;
    }

    /* Tier 3: GPU Gamma LUT */
    if (ctx->method == 0 || ctx->method == 3) {
        if (write_gamma_pct(mi.szDevice, lvl)) {
            ctx->ok = 1;
            ctx->applied_method = 3;
        }
    }
    return FALSE;
}

int32_t winctl_hw_display_set_brightness(uint32_t index, uint32_t level, int32_t method, int32_t* out_applied) {
    mon_set_ctx_t ctx = { index, 0, level, method, 0, 0 };
    EnumDisplayMonitors(NULL, NULL, monitor_set_proc, (LPARAM)&ctx);
    if (out_applied) *out_applied = ctx.applied_method;
    return ctx.ok;
}

typedef struct vcp_ctx {
    uint32_t target_index;
    uint32_t current_index;
    BYTE     code;
    DWORD    value;
    DWORD    max_value;
    int32_t  is_set;
    int32_t  ok;
} vcp_ctx_t;

static BOOL CALLBACK vcp_proc(HMONITOR hmon, HDC hdc, LPRECT lprc, LPARAM lparam) {
    (void)hdc;
    (void)lprc;
    vcp_ctx_t* ctx = (vcp_ctx_t*)lparam;
    if (ctx->current_index++ != ctx->target_index) return TRUE;

    DWORD num_phys = 0;
    if (GetNumberOfPhysicalMonitorsFromHMONITOR(hmon, &num_phys) && num_phys > 0) {
        PHYSICAL_MONITOR* pms = (PHYSICAL_MONITOR*)calloc(num_phys, sizeof(PHYSICAL_MONITOR));
        if (pms) {
            if (GetPhysicalMonitorsFromHMONITOR(hmon, num_phys, pms)) {
                if (ctx->is_set) {
                    ctx->ok = SetVCPFeature(pms[0].hPhysicalMonitor, ctx->code, ctx->value) ? 1 : 0;
                } else {
                    DWORD cur = 0, mx = 0;
                    if (GetVCPFeatureAndVCPFeatureReply(pms[0].hPhysicalMonitor, ctx->code, NULL, &cur, &mx)) {
                        ctx->value = cur;
                        ctx->max_value = mx;
                        ctx->ok = 1;
                    }
                }
                DestroyPhysicalMonitors(num_phys, pms);
            }
            free(pms);
        }
    }
    return FALSE;
}

int32_t winctl_hw_display_vcp_get(uint32_t index, uint8_t code, uint32_t* out_cur, uint32_t* out_max) {
    vcp_ctx_t ctx = { index, 0, code, 0, 0, 0, 0 };
    EnumDisplayMonitors(NULL, NULL, vcp_proc, (LPARAM)&ctx);
    if (ctx.ok) {
        if (out_cur) *out_cur = (uint32_t)ctx.value;
        if (out_max) *out_max = (uint32_t)ctx.max_value;
    }
    return ctx.ok;
}

int32_t winctl_hw_display_vcp_set(uint32_t index, uint8_t code, uint32_t val) {
    vcp_ctx_t ctx = { index, 0, code, (DWORD)val, 0, 1, 0 };
    EnumDisplayMonitors(NULL, NULL, vcp_proc, (LPARAM)&ctx);
    return ctx.ok;
}

/* ============================================================================
 * 2. NATIVE WI-FI FIRMWARE / WLAN API (wlanapi.dll)
 * ============================================================================ */

typedef struct winctl_hw_wifi_iface {
    char     guid[64];
    char     description[256];
    char     state[32];
    char     ssid[64];
    char     bssid[32];
    char     phy[32];
    uint32_t signal_pct;
    uint32_t rx_kbps;
    uint32_t tx_kbps;
    uint32_t channel_khz;
    int32_t  radio_sw_on;
    int32_t  radio_hw_on;
} winctl_hw_wifi_iface_t;

typedef struct winctl_hw_wifi_net {
    char     ssid[64];
    char     profile[128];
    uint32_t signal_pct;
    int32_t  secured;
    int32_t  connected;
    int32_t  connectable;
} winctl_hw_wifi_net_t;

static void guid_to_str(const GUID* g, char* out, size_t cap) {
    snprintf(out, cap, "%08lx-%04x-%04x-%02x%02x-%02x%02x%02x%02x%02x%02x",
             (unsigned long)g->Data1, g->Data2, g->Data3,
             g->Data4[0], g->Data4[1], g->Data4[2], g->Data4[3],
             g->Data4[4], g->Data4[5], g->Data4[6], g->Data4[7]);
}

static const char* wlan_state_name(WLAN_INTERFACE_STATE st) {
    switch (st) {
        case wlan_interface_state_not_ready: return "not_ready";
        case wlan_interface_state_connected: return "connected";
        case wlan_interface_state_ad_hoc_network_formed: return "ad_hoc";
        case wlan_interface_state_disconnecting: return "disconnecting";
        case wlan_interface_state_disconnected: return "disconnected";
        case wlan_interface_state_associating: return "associating";
        case wlan_interface_state_discovering: return "discovering";
        case wlan_interface_state_authenticating: return "authenticating";
        default: return "unknown";
    }
}

static const char* phy_type_name(DOT11_PHY_TYPE p) {
    switch ((int)p) {
        case dot11_phy_type_ofdm: return "802.11a";
        case dot11_phy_type_hrdsss: return "802.11b";
        case dot11_phy_type_erp: return "802.11g";
        case dot11_phy_type_ht: return "802.11n";
        case dot11_phy_type_vht: return "802.11ac";
        case 10: return "802.11ax";
        case 11: return "802.11be";
        default: return "unknown";
    }
}

uint32_t winctl_hw_wifi_status(winctl_hw_wifi_iface_t* out, uint32_t cap) {
    if (!out || cap == 0) return 0;
    DWORD neg = 0;
    HANDLE client = NULL;
    if (WlanOpenHandle(2, NULL, &neg, &client) != ERROR_SUCCESS) return 0;

    PWLAN_INTERFACE_INFO_LIST list = NULL;
    uint32_t count = 0;
    if (WlanEnumInterfaces(client, NULL, &list) == ERROR_SUCCESS && list) {
        for (DWORD i = 0; i < list->dwNumberOfItems && count < cap; i++) {
            WLAN_INTERFACE_INFO* info = &list->InterfaceInfo[i];
            winctl_hw_wifi_iface_t* dst = &out[count];
            memset(dst, 0, sizeof(*dst));
            guid_to_str(&info->InterfaceGuid, dst->guid, sizeof(dst->guid));
            wide_to_utf8(info->strInterfaceDescription, dst->description, sizeof(dst->description));
            snprintf(dst->state, sizeof(dst->state), "%s", wlan_state_name(info->isState));
            dst->radio_sw_on = -1;
            dst->radio_hw_on = -1;

            DWORD sz = 0;
            PVOID data = NULL;
            if (WlanQueryInterface(client, &info->InterfaceGuid, wlan_intf_opcode_radio_state,
                                   NULL, &sz, &data, NULL) == ERROR_SUCCESS && data) {
                PWLAN_RADIO_STATE rs = (PWLAN_RADIO_STATE)data;
                if (rs->dwNumberOfPhys > 0) {
                    dst->radio_sw_on = (rs->PhyRadioState[0].dot11SoftwareRadioState == dot11_radio_state_on) ? 1 : 0;
                    dst->radio_hw_on = (rs->PhyRadioState[0].dot11HardwareRadioState == dot11_radio_state_on) ? 1 : 0;
                }
                WlanFreeMemory(data);
            }

            if (info->isState == wlan_interface_state_connected) {
                data = NULL; sz = 0;
                if (WlanQueryInterface(client, &info->InterfaceGuid, wlan_intf_opcode_current_connection,
                                       NULL, &sz, &data, NULL) == ERROR_SUCCESS && data) {
                    PWLAN_CONNECTION_ATTRIBUTES ca = (PWLAN_CONNECTION_ATTRIBUTES)data;
                    size_t slen = ca->wlanAssociationAttributes.dot11Ssid.uSSIDLength;
                    if (slen >= sizeof(dst->ssid)) slen = sizeof(dst->ssid) - 1;
                    memcpy(dst->ssid, ca->wlanAssociationAttributes.dot11Ssid.ucSSID, slen);
                    dst->ssid[slen] = '\0';
                    const unsigned char* b = ca->wlanAssociationAttributes.dot11Bssid;
                    snprintf(dst->bssid, sizeof(dst->bssid), "%02X:%02X:%02X:%02X:%02X:%02X",
                             b[0], b[1], b[2], b[3], b[4], b[5]);
                    snprintf(dst->phy, sizeof(dst->phy), "%s",
                             phy_type_name(ca->wlanAssociationAttributes.dot11PhyType));
                    dst->signal_pct = ca->wlanAssociationAttributes.wlanSignalQuality;
                    dst->rx_kbps = ca->wlanAssociationAttributes.ulRxRate;
                    dst->tx_kbps = ca->wlanAssociationAttributes.ulTxRate;
                    WlanFreeMemory(data);
                }

                data = NULL; sz = 0;
                if (WlanQueryInterface(client, &info->InterfaceGuid, wlan_intf_opcode_channel_number,
                                       NULL, &sz, &data, NULL) == ERROR_SUCCESS && data) {
                    dst->channel_khz = *(ULONG*)data;
                    WlanFreeMemory(data);
                }
            }
            count++;
        }
        WlanFreeMemory(list);
    }

    WlanCloseHandle(client, NULL);
    return count;
}

uint32_t winctl_hw_wifi_networks(winctl_hw_wifi_net_t* out, uint32_t cap, int32_t trigger_scan) {
    if (!out || cap == 0) return 0;
    DWORD neg = 0;
    HANDLE client = NULL;
    if (WlanOpenHandle(2, NULL, &neg, &client) != ERROR_SUCCESS) return 0;

    PWLAN_INTERFACE_INFO_LIST list = NULL;
    uint32_t count = 0;
    if (WlanEnumInterfaces(client, NULL, &list) == ERROR_SUCCESS && list && list->dwNumberOfItems > 0) {
        GUID guid = list->InterfaceInfo[0].InterfaceGuid;
        if (trigger_scan) {
            WlanScan(client, &guid, NULL, NULL, NULL);
            Sleep(400);
        }
        PWLAN_AVAILABLE_NETWORK_LIST nets = NULL;
        if (WlanGetAvailableNetworkList(client, &guid, WLAN_AVAILABLE_NETWORK_INCLUDE_ALL_MANUAL_HIDDEN_PROFILES,
                                         NULL, &nets) == ERROR_SUCCESS && nets) {
            for (DWORD i = 0; i < nets->dwNumberOfItems && count < cap; i++) {
                WLAN_AVAILABLE_NETWORK* n = &nets->Network[i];
                if (n->dot11Ssid.uSSIDLength == 0) continue;
                winctl_hw_wifi_net_t* dst = &out[count];
                memset(dst, 0, sizeof(*dst));
                size_t slen = n->dot11Ssid.uSSIDLength;
                if (slen >= sizeof(dst->ssid)) slen = sizeof(dst->ssid) - 1;
                memcpy(dst->ssid, n->dot11Ssid.ucSSID, slen);
                dst->ssid[slen] = '\0';
                wide_to_utf8(n->strProfileName, dst->profile, sizeof(dst->profile));
                dst->signal_pct = n->wlanSignalQuality;
                dst->secured = n->bSecurityEnabled ? 1 : 0;
                dst->connected = (n->dwFlags & WLAN_AVAILABLE_NETWORK_CONNECTED) ? 1 : 0;
                dst->connectable = n->bNetworkConnectable ? 1 : 0;
                count++;
            }
            WlanFreeMemory(nets);
        }
        WlanFreeMemory(list);
    }

    WlanCloseHandle(client, NULL);
    return count;
}

int32_t winctl_hw_wifi_connect(const char* profile_utf8) {
    if (!profile_utf8 || !profile_utf8[0]) return ERROR_INVALID_PARAMETER;
    DWORD neg = 0;
    HANDLE client = NULL;
    DWORD err = WlanOpenHandle(2, NULL, &neg, &client);
    if (err != ERROR_SUCCESS) return (int32_t)err;

    PWLAN_INTERFACE_INFO_LIST list = NULL;
    err = WlanEnumInterfaces(client, NULL, &list);
    if (err == ERROR_SUCCESS && list && list->dwNumberOfItems > 0) {
        wchar_t prof[256];
        utf8_to_wide(profile_utf8, prof, 256);
        WLAN_CONNECTION_PARAMETERS params;
        memset(&params, 0, sizeof(params));
        params.wlanConnectionMode = wlan_connection_mode_profile;
        params.strProfile = prof;
        params.dot11BssType = dot11_BSS_type_infrastructure;
        err = WlanConnect(client, &list->InterfaceInfo[0].InterfaceGuid, &params, NULL);
        WlanFreeMemory(list);
    } else if (err == ERROR_SUCCESS) {
        err = ERROR_NOT_FOUND;
    }
    WlanCloseHandle(client, NULL);
    return (int32_t)err;
}

int32_t winctl_hw_wifi_disconnect(void) {
    DWORD neg = 0;
    HANDLE client = NULL;
    DWORD err = WlanOpenHandle(2, NULL, &neg, &client);
    if (err != ERROR_SUCCESS) return (int32_t)err;

    PWLAN_INTERFACE_INFO_LIST list = NULL;
    err = WlanEnumInterfaces(client, NULL, &list);
    if (err == ERROR_SUCCESS && list && list->dwNumberOfItems > 0) {
        err = WlanDisconnect(client, &list->InterfaceInfo[0].InterfaceGuid, NULL);
        WlanFreeMemory(list);
    } else if (err == ERROR_SUCCESS) {
        err = ERROR_NOT_FOUND;
    }
    WlanCloseHandle(client, NULL);
    return (int32_t)err;
}

int32_t winctl_hw_wifi_radio(int32_t enable) {
    DWORD neg = 0;
    HANDLE client = NULL;
    DWORD err = WlanOpenHandle(2, NULL, &neg, &client);
    if (err != ERROR_SUCCESS) return (int32_t)err;

    PWLAN_INTERFACE_INFO_LIST list = NULL;
    err = WlanEnumInterfaces(client, NULL, &list);
    if (err == ERROR_SUCCESS && list && list->dwNumberOfItems > 0) {
        WLAN_PHY_RADIO_STATE state;
        memset(&state, 0, sizeof(state));
        state.dwPhyIndex = 0;
        state.dot11SoftwareRadioState = enable ? dot11_radio_state_on : dot11_radio_state_off;
        err = WlanSetInterface(client, &list->InterfaceInfo[0].InterfaceGuid,
                               wlan_intf_opcode_radio_state, sizeof(state), &state, NULL);
        WlanFreeMemory(list);
    } else if (err == ERROR_SUCCESS) {
        err = ERROR_NOT_FOUND;
    }
    WlanCloseHandle(client, NULL);
    return (int32_t)err;
}

/* ============================================================================
 * 3. ETHERNET & NETWORK ADAPTERS (iphlpapi.dll + setupapi.dll)
 * ============================================================================ */

typedef struct winctl_hw_net_adapter {
    uint32_t if_index;
    char     name[128];
    char     description[256];
    char     kind[32];
    char     status[24];
    char     mac[32];
    char     ipv4[64];
    uint64_t tx_mbps;
    uint64_t rx_mbps;
    uint64_t in_bytes;
    uint64_t out_bytes;
    uint32_t mtu;
} winctl_hw_net_adapter_t;

static const char* if_type_name(DWORD t) {
    switch (t) {
        case IF_TYPE_ETHERNET_CSMACD: return "ethernet";
        case IF_TYPE_IEEE80211: return "wifi";
        case IF_TYPE_SOFTWARE_LOOPBACK: return "loopback";
        case IF_TYPE_TUNNEL: return "tunnel";
        case IF_TYPE_PROP_VIRTUAL: return "virtual";
        default: return "other";
    }
}

static const char* oper_status_name(IF_OPER_STATUS s) {
    switch (s) {
        case IfOperStatusUp: return "up";
        case IfOperStatusDown: return "down";
        case IfOperStatusDormant: return "dormant";
        case IfOperStatusNotPresent: return "not_present";
        case IfOperStatusLowerLayerDown: return "disconnected";
        default: return "unknown";
    }
}

uint32_t winctl_hw_net_list(winctl_hw_net_adapter_t* out, uint32_t cap, int32_t include_loopback) {
    if (!out || cap == 0) return 0;
    ULONG buf_len = 32768;
    PIP_ADAPTER_ADDRESSES addrs = (PIP_ADAPTER_ADDRESSES)malloc(buf_len);
    if (!addrs) return 0;

    ULONG ret = GetAdaptersAddresses(AF_UNSPEC, GAA_FLAG_INCLUDE_PREFIX, NULL, addrs, &buf_len);
    if (ret == ERROR_BUFFER_OVERFLOW) {
        free(addrs);
        addrs = (PIP_ADAPTER_ADDRESSES)malloc(buf_len);
        if (!addrs) return 0;
        ret = GetAdaptersAddresses(AF_UNSPEC, GAA_FLAG_INCLUDE_PREFIX, NULL, addrs, &buf_len);
    }
    if (ret != NO_ERROR) {
        free(addrs);
        return 0;
    }

    uint32_t count = 0;
    for (PIP_ADAPTER_ADDRESSES a = addrs; a && count < cap; a = a->Next) {
        if (!include_loopback && a->IfType == IF_TYPE_SOFTWARE_LOOPBACK) continue;

        winctl_hw_net_adapter_t* d = &out[count];
        memset(d, 0, sizeof(*d));
        d->if_index = a->IfIndex;
        wide_to_utf8(a->FriendlyName, d->name, sizeof(d->name));
        wide_to_utf8(a->Description, d->description, sizeof(d->description));
        snprintf(d->kind, sizeof(d->kind), "%s", if_type_name(a->IfType));
        snprintf(d->status, sizeof(d->status), "%s", oper_status_name(a->OperStatus));
        d->mtu = a->Mtu;
        d->tx_mbps = (a->TransmitLinkSpeed == ~0ULL || a->OperStatus != IfOperStatusUp)
            ? 0 : (a->TransmitLinkSpeed / 1000000ULL);
        d->rx_mbps = (a->ReceiveLinkSpeed == ~0ULL || a->OperStatus != IfOperStatusUp)
            ? 0 : (a->ReceiveLinkSpeed / 1000000ULL);

        if (a->PhysicalAddressLength == 6) {
            const BYTE* m = a->PhysicalAddress;
            snprintf(d->mac, sizeof(d->mac), "%02X:%02X:%02X:%02X:%02X:%02X",
                     m[0], m[1], m[2], m[3], m[4], m[5]);
        }

        for (PIP_ADAPTER_UNICAST_ADDRESS u = a->FirstUnicastAddress; u; u = u->Next) {
            if (u->Address.lpSockaddr && u->Address.lpSockaddr->sa_family == AF_INET) {
                struct sockaddr_in* sin = (struct sockaddr_in*)u->Address.lpSockaddr;
                inet_ntop(AF_INET, &sin->sin_addr, d->ipv4, sizeof(d->ipv4));
                break;
            }
        }

        MIB_IF_ROW2 row;
        memset(&row, 0, sizeof(row));
        row.InterfaceLuid = a->Luid;
        if (GetIfEntry2(&row) == NO_ERROR) {
            d->in_bytes = row.InOctets;
            d->out_bytes = row.OutOctets;
        }
        count++;
    }

    free(addrs);
    return count;
}

/* Native SetupAPI DIF_PROPERTYCHANGE enable/disable by adapter description substring.
   Returns 0 on success, ERROR_ACCESS_DENIED (5) if elevation is required, or Win32 error code. */
int32_t winctl_hw_net_set_device_state(const char* desc_substr_utf8, int32_t enable) {
    if (!desc_substr_utf8 || !desc_substr_utf8[0]) return ERROR_INVALID_PARAMETER;

    HDEVINFO devinfo = SetupDiGetClassDevsW(&GUID_DEVCLASS_NET, NULL, NULL, DIGCF_PRESENT);
    if (devinfo == INVALID_HANDLE_VALUE) return (int32_t)GetLastError();

    SP_DEVINFO_DATA did;
    memset(&did, 0, sizeof(did));
    did.cbSize = sizeof(did);

    int32_t result = ERROR_NOT_FOUND;
    for (DWORD i = 0; SetupDiEnumDeviceInfo(devinfo, i, &did); i++) {
        wchar_t wdesc[256] = {0};
        char desc[256] = {0};
        if (!SetupDiGetDeviceRegistryPropertyW(devinfo, &did, SPDRP_FRIENDLYNAME, NULL,
                                               (PBYTE)wdesc, sizeof(wdesc), NULL)) {
            SetupDiGetDeviceRegistryPropertyW(devinfo, &did, SPDRP_DEVICEDESC, NULL,
                                              (PBYTE)wdesc, sizeof(wdesc), NULL);
        }
        wide_to_utf8(wdesc, desc, sizeof(desc));

        /* Case-insensitive substring match */
        char desc_l[256], needle_l[256];
        size_t j;
        for (j = 0; j < 255 && desc[j]; j++) {
            desc_l[j] = (desc[j] >= 'A' && desc[j] <= 'Z') ? (char)(desc[j] + 32) : desc[j];
        }
        desc_l[j] = '\0';
        for (j = 0; j < 255 && desc_substr_utf8[j]; j++) {
            char c = desc_substr_utf8[j];
            needle_l[j] = (c >= 'A' && c <= 'Z') ? (char)(c + 32) : c;
        }
        needle_l[j] = '\0';

        if (strstr(desc_l, needle_l) == NULL) continue;

        SP_PROPCHANGE_PARAMS pcp;
        memset(&pcp, 0, sizeof(pcp));
        pcp.ClassInstallHeader.cbSize = sizeof(SP_CLASSINSTALL_HEADER);
        pcp.ClassInstallHeader.InstallFunction = DIF_PROPERTYCHANGE;
        pcp.StateChange = enable ? DICS_ENABLE : DICS_DISABLE;
        pcp.Scope = DICS_FLAG_CONFIGSPECIFIC;
        pcp.HwProfile = 0;

        if (!SetupDiSetClassInstallParamsW(devinfo, &did, &pcp.ClassInstallHeader, sizeof(pcp))) {
            result = (int32_t)GetLastError();
            break;
        }
        if (!SetupDiCallClassInstaller(DIF_PROPERTYCHANGE, devinfo, &did)) {
            result = (int32_t)GetLastError();
            break;
        }
        result = ERROR_SUCCESS;
        break;
    }

    SetupDiDestroyDeviceInfoList(devinfo);
    return result;
}
