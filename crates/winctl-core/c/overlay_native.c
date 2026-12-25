#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <windowsx.h>
#include <dwmapi.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <math.h>

#ifndef DWMWA_USE_IMMERSIVE_DARK_MODE
#define DWMWA_USE_IMMERSIVE_DARK_MODE 20
#endif
#ifndef DWMWA_WINDOW_CORNER_PREFERENCE
#define DWMWA_WINDOW_CORNER_PREFERENCE 33
#endif
#ifndef DWMWCP_ROUND
#define DWMWCP_ROUND 2
#endif

static void wide_to_utf8(const wchar_t* src, char* dst, size_t cap) {
    if (!dst || cap == 0) return;
    dst[0] = '\0';
    if (!src) return;
    if (WideCharToMultiByte(CP_UTF8, 0, src, -1, dst, (int)cap, NULL, NULL) <= 0) {
        dst[0] = '\0';
    }
}

static void utf8_to_wide(const char* src, wchar_t* dst, size_t cap) {
    if (!dst || cap == 0) return;
    dst[0] = L'\0';
    if (!src) return;
    if (MultiByteToWideChar(CP_UTF8, 0, src, -1, dst, (int)cap) <= 0) {
        dst[0] = L'\0';
    }
}

static void copy_utf8_to_clipboard(HWND owner, const char* utf8) {
    if (!utf8) return;
    int wlen = MultiByteToWideChar(CP_UTF8, 0, utf8, -1, NULL, 0);
    if (wlen <= 0) return;
    HGLOBAL hg = GlobalAlloc(GMEM_MOVEABLE, (size_t)wlen * sizeof(wchar_t));
    if (!hg) return;
    wchar_t* mem = (wchar_t*)GlobalLock(hg);
    if (mem) {
        MultiByteToWideChar(CP_UTF8, 0, utf8, -1, mem, wlen);
        GlobalUnlock(hg);
        if (OpenClipboard(owner)) {
            EmptyClipboard();
            SetClipboardData(CF_UNICODETEXT, hg);
            CloseClipboard();
            return;
        }
    }
    GlobalFree(hg);
}

static void apply_dwm_dark_round(HWND hwnd) {
    BOOL dark = TRUE;
    DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &dark, sizeof(dark));
    DWORD corner = DWMWCP_ROUND;
    DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &corner, sizeof(corner));
}

static HBITMAP create_argb_dib(int w, int h, uint32_t** out_pixels) {
    HDC screen = GetDC(NULL);
    BITMAPINFO bmi;
    memset(&bmi, 0, sizeof(bmi));
    bmi.bmiHeader.biSize = sizeof(BITMAPINFOHEADER);
    bmi.bmiHeader.biWidth = w;
    bmi.bmiHeader.biHeight = -h; /* top-down */
    bmi.bmiHeader.biPlanes = 1;
    bmi.bmiHeader.biBitCount = 32;
    bmi.bmiHeader.biCompression = BI_RGB;
    void* bits = NULL;
    HBITMAP hbm = CreateDIBSection(screen, &bmi, DIB_RGB_COLORS, &bits, NULL, 0);
    ReleaseDC(NULL, screen);
    if (out_pixels) *out_pixels = (uint32_t*)bits;
    return hbm;
}

static HBITMAP capture_vscreen_dib(int vx, int vy, int vw, int vh, uint8_t** out_bits) {
    uint32_t* px = NULL;
    HBITMAP hbm = create_argb_dib(vw, vh, &px);
    if (hbm) {
        HDC screen = GetDC(NULL);
        HDC mem = CreateCompatibleDC(screen);
        HGDIOBJ old = SelectObject(mem, hbm);
        BitBlt(mem, 0, 0, vw, vh, screen, vx, vy, SRCCOPY | CAPTUREBLT);
        SelectObject(mem, old);
        DeleteDC(mem);
        ReleaseDC(NULL, screen);
    }
    if (out_bits) *out_bits = (uint8_t*)px;
    return hbm;
}

/* Premultiplied BGRA pixel helper */
static inline uint32_t premul_bgra(uint8_t r, uint8_t g, uint8_t b, uint8_t a) {
    uint32_t pr = ((uint32_t)r * a + 127) / 255;
    uint32_t pg = ((uint32_t)g * a + 127) / 255;
    uint32_t pb = ((uint32_t)b * a + 127) / 255;
    return ((uint32_t)a << 24) | (pr << 16) | (pg << 8) | pb;
}

static void fill_px(uint32_t* px, int w, int h, uint32_t val) {
    size_t n = (size_t)w * (size_t)h;
    for (size_t i = 0; i < n; i++) px[i] = val;
}

static void fill_rect_px(uint32_t* px, int w, int h, int x0, int y0, int x1, int y1, uint32_t val) {
    if (x0 < 0) x0 = 0;
    if (y0 < 0) y0 = 0;
    if (x1 > w) x1 = w;
    if (y1 > h) y1 = h;
    for (int y = y0; y < y1; y++) {
        uint32_t* row = px + (size_t)y * (size_t)w;
        for (int x = x0; x < x1; x++) row[x] = val;
    }
}

static void draw_rect_border_px(uint32_t* px, int w, int h, int x0, int y0, int x1, int y1, int t, uint32_t val) {
    if (x0 > x1) { int tmp = x0; x0 = x1; x1 = tmp; }
    if (y0 > y1) { int tmp = y0; y0 = y1; y1 = tmp; }
    fill_rect_px(px, w, h, x0, y0, x1, y0 + t, val);
    fill_rect_px(px, w, h, x0, y1 - t, x1, y1, val);
    fill_rect_px(px, w, h, x0, y0, x0 + t, y1, val);
    fill_rect_px(px, w, h, x1 - t, y0, x1, y1, val);
}

static void draw_disc_px(uint32_t* px, int w, int h, int cx, int cy, int r, uint32_t val) {
    int r2 = r * r;
    for (int dy = -r; dy <= r; dy++) {
        int y = cy + dy;
        if (y < 0 || y >= h) continue;
        uint32_t* row = px + (size_t)y * (size_t)w;
        for (int dx = -r; dx <= r; dx++) {
            if (dx * dx + dy * dy <= r2) {
                int x = cx + dx;
                if (x >= 0 && x < w) row[x] = val;
            }
        }
    }
}

static void draw_line_px(uint32_t* px, int w, int h, int x0, int y0, int x1, int y1, int rad, uint32_t val) {
    int dx = abs(x1 - x0), sx = x0 < x1 ? 1 : -1;
    int dy = -abs(y1 - y0), sy = y0 < y1 ? 1 : -1;
    int err = dx + dy;
    for (;;) {
        draw_disc_px(px, w, h, x0, y0, rad, val);
        if (x0 == x1 && y0 == y1) break;
        int e2 = 2 * err;
        if (e2 >= dy) { err += dy; x0 += sx; }
        if (e2 <= dx) { err += dx; y0 += sy; }
    }
}

static void draw_arrow_px(uint32_t* px, int w, int h, POINT a, POINT b, int rad, uint32_t val) {
    draw_line_px(px, w, h, a.x, a.y, b.x, b.y, rad, val);
    double dx = (double)(b.x - a.x);
    double dy = (double)(b.y - a.y);
    double len = sqrt(dx * dx + dy * dy);
    if (len < 8.0) return;
    double ux = dx / len, uy = dy / len;
    double sz = 14.0 + rad * 2.0;
    int l1x = (int)(b.x - ux * sz - uy * sz * 0.48);
    int l1y = (int)(b.y - uy * sz + ux * sz * 0.48);
    int l2x = (int)(b.x - ux * sz + uy * sz * 0.48);
    int l2y = (int)(b.y - uy * sz - ux * sz * 0.48);
    draw_line_px(px, w, h, b.x, b.y, l1x, l1y, rad, val);
    draw_line_px(px, w, h, b.x, b.y, l2x, l2y, rad, val);
}

/* Measure wide string width using font */
static int measure_text_w(HDC dc, HFONT font, const wchar_t* text) {
    HGDIOBJ of = SelectObject(dc, font);
    RECT r = { 0, 0, 0, 0 };
    DrawTextW(dc, text, -1, &r, DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX);
    SelectObject(dc, of);
    return r.right - r.left;
}

/* Draw crisp opaque text onto a premultiplied ARGB DIB by fixing alpha after GDI DrawTextW */
static void draw_label_pill(
    HDC mem_dc, uint32_t* px, int w, int h,
    int x0, int y0, int x1, int y1,
    uint8_t bg_a, COLORREF border_col, HFONT font, const wchar_t* text
) {
    if (x0 < 0) x0 = 0;
    if (y0 < 0) y0 = 0;
    if (x1 > w) x1 = w;
    if (y1 > h) y1 = h;
    if (x1 <= x0 + 4 || y1 <= y0 + 4) return;

    uint32_t bg = premul_bgra(16, 20, 28, bg_a);
    uint32_t bd = premul_bgra(GetRValue(border_col), GetGValue(border_col), GetBValue(border_col), 220);
    fill_rect_px(px, w, h, x0, y0, x1, y1, bg);
    draw_rect_border_px(px, w, h, x0, y0, x1, y1, 1, bd);

    int tw = x1 - x0 - 12;
    int th = y1 - y0 - 4;
    if (tw <= 0 || th <= 0) return;
    uint32_t* tpx = NULL;
    HBITMAP tbm = create_argb_dib(tw, th, &tpx);
    if (!tbm || !tpx) return;
    fill_px(tpx, tw, th, 0);
    HDC tdc = CreateCompatibleDC(mem_dc);
    HGDIOBJ obm = SelectObject(tdc, tbm);
    HGDIOBJ of = SelectObject(tdc, font);
    SetBkMode(tdc, TRANSPARENT);
    SetTextColor(tdc, RGB(230, 237, 243));
    RECT tr = { 0, 0, tw, th };
    DrawTextW(tdc, text, -1, &tr, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
    SelectObject(tdc, of);
    SelectObject(tdc, obm);
    DeleteDC(tdc);

    for (int y = 0; y < th; y++) {
        uint32_t* srow = tpx + (size_t)y * (size_t)tw;
        uint32_t* drow = px + (size_t)(y0 + 2 + y) * (size_t)w + (size_t)(x0 + 6);
        for (int x = 0; x < tw; x++) {
            uint32_t sp = srow[x];
            uint8_t sr = (uint8_t)((sp >> 16) & 0xFF);
            uint8_t sg = (uint8_t)((sp >> 8) & 0xFF);
            uint8_t sb = (uint8_t)(sp & 0xFF);
            uint8_t lum = (uint8_t)((sr + sg + sb) / 3);
            if (lum > 18) {
                drow[x] = premul_bgra(236, 241, 247, (uint8_t)((lum * 245) / 255));
            }
        }
    }
    DeleteObject(tbm);
}

static void push_layered(HWND hwnd, HDC mem_dc, int vx, int vy, int vw, int vh) {
    HDC screen = GetDC(NULL);
    POINT dst = { vx, vy };
    POINT src = { 0, 0 };
    SIZE sz = { vw, vh };
    BLENDFUNCTION bf;
    bf.BlendOp = AC_SRC_OVER;
    bf.BlendFlags = 0;
    bf.SourceConstantAlpha = 255;
    bf.AlphaFormat = AC_SRC_ALPHA;
    UpdateLayeredWindow(hwnd, screen, &dst, &sz, mem_dc, &src, 0, &bf, ULW_ALPHA);
    ReleaseDC(NULL, screen);
}

/* ============================================================================
 * 1. NATIVE BRIEF-ANSWER HUD (translucent glass, non-focus-stealing)
 * ============================================================================ */

typedef struct hud_state {
    wchar_t title[128];
    wchar_t text[2048];
    char    text_utf8[2048];
    HFONT   font_title;
    HFONT   font_body;
    HFONT   font_hint;
} hud_state_t;

static LRESULT CALLBACK hud_wndproc(HWND hwnd, UINT msg, WPARAM wp, LPARAM lp) {
    hud_state_t* st = (hud_state_t*)GetWindowLongPtrW(hwnd, GWLP_USERDATA);
    switch (msg) {
        case WM_NCCREATE: {
            CREATESTRUCTW* cs = (CREATESTRUCTW*)lp;
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, (LONG_PTR)cs->lpCreateParams);
            return TRUE;
        }
        case WM_PAINT: {
            PAINTSTRUCT ps;
            HDC hdc = BeginPaint(hwnd, &ps);
            RECT rc;
            GetClientRect(hwnd, &rc);

            HBRUSH bg = CreateSolidBrush(RGB(18, 22, 30));
            FillRect(hdc, &rc, bg);
            DeleteObject(bg);

            HPEN border = CreatePen(PS_SOLID, 1, RGB(64, 78, 98));
            HGDIOBJ op = SelectObject(hdc, border);
            HGDIOBJ ob = SelectObject(hdc, GetStockObject(NULL_BRUSH));
            Rectangle(hdc, 0, 0, rc.right, rc.bottom);
            SelectObject(hdc, ob);
            SelectObject(hdc, op);
            DeleteObject(border);

            SetBkMode(hdc, TRANSPARENT);
            if (st) {
                RECT tr = { 14, 10, rc.right - 14, 30 };
                HGDIOBJ of = SelectObject(hdc, st->font_title);
                SetTextColor(hdc, RGB(147, 197, 253));
                DrawTextW(hdc, st->title, -1, &tr, DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS);

                RECT br = { 14, 34, rc.right - 14, rc.bottom - 22 };
                SelectObject(hdc, st->font_body);
                SetTextColor(hdc, RGB(226, 232, 240));
                DrawTextW(hdc, st->text, -1, &br, DT_LEFT | DT_WORDBREAK | DT_NOPREFIX);

                RECT hr = { 14, rc.bottom - 19, rc.right - 14, rc.bottom - 5 };
                SelectObject(hdc, st->font_hint);
                SetTextColor(hdc, RGB(120, 134, 152));
                DrawTextW(hdc, L"Click dismiss  |  Right-click copy", -1, &hr, DT_RIGHT | DT_SINGLELINE);
                SelectObject(hdc, of);
            }
            EndPaint(hwnd, &ps);
            return 0;
        }
        case WM_LBUTTONUP:
        case WM_TIMER:
            DestroyWindow(hwnd);
            return 0;
        case WM_RBUTTONUP:
            if (st) copy_utf8_to_clipboard(hwnd, st->text_utf8);
            DestroyWindow(hwnd);
            return 0;
        case WM_DESTROY:
            PostQuitMessage(0);
            return 0;
        default:
            return DefWindowProcW(hwnd, msg, wp, lp);
    }
}

int32_t winctl_overlay_hud_show(
    const char* title_utf8,
    const char* text_utf8,
    uint32_t ttl_ms,
    int32_t pos_x,
    int32_t pos_y
) {
    HINSTANCE hinst = GetModuleHandleW(NULL);
    const wchar_t* cls = L"WinCtlHudOverlayClass";
    WNDCLASSW wc;
    memset(&wc, 0, sizeof(wc));
    wc.lpfnWndProc = hud_wndproc;
    wc.hInstance = hinst;
    wc.hCursor = LoadCursorW(NULL, IDC_ARROW);
    wc.lpszClassName = cls;
    RegisterClassW(&wc);

    hud_state_t st;
    memset(&st, 0, sizeof(st));
    utf8_to_wide(title_utf8 && title_utf8[0] ? title_utf8 : "winctl", st.title, 128);
    utf8_to_wide(text_utf8 ? text_utf8 : "", st.text, 2048);
    if (text_utf8) snprintf(st.text_utf8, sizeof(st.text_utf8), "%s", text_utf8);
    st.font_title = CreateFontW(-13, 0, 0, 0, FW_SEMIBOLD, FALSE, FALSE, FALSE,
                                DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS,
                                CLEARTYPE_QUALITY, DEFAULT_PITCH, L"Segoe UI");
    st.font_body = CreateFontW(-14, 0, 0, 0, FW_NORMAL, FALSE, FALSE, FALSE,
                               DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS,
                               CLEARTYPE_QUALITY, DEFAULT_PITCH, L"Segoe UI");
    st.font_hint = CreateFontW(-11, 0, 0, 0, FW_NORMAL, FALSE, FALSE, FALSE,
                               DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS,
                               CLEARTYPE_QUALITY, DEFAULT_PITCH, L"Segoe UI");

    int card_w = 380;
    HDC tmp = GetDC(NULL);
    HGDIOBJ of = SelectObject(tmp, st.font_body);
    RECT calc = { 0, 0, card_w - 28, 0 };
    DrawTextW(tmp, st.text, -1, &calc, DT_CALCRECT | DT_WORDBREAK | DT_NOPREFIX);
    SelectObject(tmp, of);
    ReleaseDC(NULL, tmp);

    int card_h = (calc.bottom - calc.top) + 64;
    if (card_h < 88) card_h = 88;
    if (card_h > 360) card_h = 360;

    RECT work;
    SystemParametersInfoW(SPI_GETWORKAREA, 0, &work, 0);
    int x = (pos_x >= 0) ? pos_x : (work.right - card_w - 20);
    int y = (pos_y >= 0) ? pos_y : (work.top + 20);
    if (x + card_w > work.right) x = work.right - card_w - 12;
    if (y + card_h > work.bottom) y = work.bottom - card_h - 12;

    HWND hwnd = CreateWindowExW(
        WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED,
        cls, L"winctl HUD",
        WS_POPUP,
        x, y, card_w, card_h,
        NULL, NULL, hinst, &st
    );
    if (!hwnd) {
        DeleteObject(st.font_title); DeleteObject(st.font_body); DeleteObject(st.font_hint);
        return 0;
    }
    SetLayeredWindowAttributes(hwnd, 0, 218, LWA_ALPHA);
    apply_dwm_dark_round(hwnd);
    ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    UpdateWindow(hwnd);
    SetTimer(hwnd, 1, ttl_ms > 0 ? ttl_ms : 4000, NULL);

    MSG msg;
    while (GetMessageW(&msg, NULL, 0, 0) > 0) {
        TranslateMessage(&msg);
        DispatchMessageW(&msg);
    }

    DeleteObject(st.font_title); DeleteObject(st.font_body); DeleteObject(st.font_hint);
    return 1;
}

/* ============================================================================
 * 2. ANYWHERE PROMPT (sleek translucent floating Win32 bar)
 * ============================================================================ */

typedef struct winctl_prompt_result {
    int32_t  submitted;
    uint64_t prev_hwnd;
    int32_t  cursor_x;
    int32_t  cursor_y;
    char     text[2048];
} winctl_prompt_result_t;

typedef struct prompt_state {
    HWND     hwnd;
    HWND     edit;
    WNDPROC  orig_edit_proc;
    HFONT    font_hdr;
    HFONT    font_edit;
    HFONT    font_hint;
    HBRUSH   br_bg;
    HBRUSH   br_edit;
    wchar_t  header[256];
    int32_t  submitted;
    char     out_text[2048];
} prompt_state_t;

static LRESULT CALLBACK prompt_edit_subclass(HWND hwnd, UINT msg, WPARAM wp, LPARAM lp) {
    prompt_state_t* st = (prompt_state_t*)GetWindowLongPtrW(hwnd, GWLP_USERDATA);
    if (msg == WM_KEYDOWN) {
        if (wp == VK_RETURN) {
            if (st) {
                wchar_t wbuf[1024] = {0};
                GetWindowTextW(hwnd, wbuf, 1024);
                wide_to_utf8(wbuf, st->out_text, sizeof(st->out_text));
                st->submitted = 1;
                DestroyWindow(st->hwnd);
            }
            return 0;
        }
        if (wp == VK_ESCAPE) {
            if (st) {
                st->submitted = 0;
                DestroyWindow(st->hwnd);
            }
            return 0;
        }
    }
    return st ? CallWindowProcW(st->orig_edit_proc, hwnd, msg, wp, lp) : DefWindowProcW(hwnd, msg, wp, lp);
}

static LRESULT CALLBACK prompt_wndproc(HWND hwnd, UINT msg, WPARAM wp, LPARAM lp) {
    prompt_state_t* st = (prompt_state_t*)GetWindowLongPtrW(hwnd, GWLP_USERDATA);
    switch (msg) {
        case WM_NCCREATE: {
            CREATESTRUCTW* cs = (CREATESTRUCTW*)lp;
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, (LONG_PTR)cs->lpCreateParams);
            return TRUE;
        }
        case WM_PAINT: {
            PAINTSTRUCT ps;
            HDC hdc = BeginPaint(hwnd, &ps);
            RECT rc;
            GetClientRect(hwnd, &rc);
            if (st) {
                FillRect(hdc, &rc, st->br_bg);
                HPEN pen = CreatePen(PS_SOLID, 1, RGB(68, 82, 104));
                HGDIOBJ op = SelectObject(hdc, pen);
                HGDIOBJ ob = SelectObject(hdc, GetStockObject(NULL_BRUSH));
                Rectangle(hdc, 0, 0, rc.right, rc.bottom);
                SelectObject(hdc, ob);
                SelectObject(hdc, op);
                DeleteObject(pen);

                SetBkMode(hdc, TRANSPARENT);
                HGDIOBJ of = SelectObject(hdc, st->font_hdr);
                SetTextColor(hdc, RGB(147, 197, 253));
                RECT hr = { 14, 8, rc.right - 160, 26 };
                DrawTextW(hdc, st->header, -1, &hr, DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS);

                SelectObject(hdc, st->font_hint);
                SetTextColor(hdc, RGB(120, 134, 152));
                RECT fr = { rc.right - 160, 9, rc.right - 14, 26 };
                DrawTextW(hdc, L"Enter send  |  Esc close", -1, &fr, DT_RIGHT | DT_SINGLELINE);
                SelectObject(hdc, of);
            }
            EndPaint(hwnd, &ps);
            return 0;
        }
        case WM_CTLCOLOREDIT: {
            HDC hdc = (HDC)wp;
            SetTextColor(hdc, RGB(236, 241, 247));
            SetBkColor(hdc, RGB(24, 30, 41));
            return st ? (LRESULT)st->br_edit : (LRESULT)GetStockObject(BLACK_BRUSH);
        }
        case WM_ACTIVATE:
        case WM_LBUTTONDOWN:
            if (st && st->edit) SetFocus(st->edit);
            return 0;
        case WM_KEYDOWN:
            if (st && wp == VK_ESCAPE) {
                st->submitted = 0;
                DestroyWindow(hwnd);
                return 0;
            }
            if (st && wp == VK_RETURN && st->edit) {
                wchar_t wbuf[1024] = {0};
                GetWindowTextW(st->edit, wbuf, 1024);
                wide_to_utf8(wbuf, st->out_text, sizeof(st->out_text));
                st->submitted = 1;
                DestroyWindow(hwnd);
                return 0;
            }
            return DefWindowProcW(hwnd, msg, wp, lp);
        case WM_TIMER:
            if (st) st->submitted = 0;
            DestroyWindow(hwnd);
            return 0;
        case WM_DESTROY:
            PostQuitMessage(0);
            return 0;
        default:
            return DefWindowProcW(hwnd, msg, wp, lp);
    }
}

int32_t winctl_overlay_prompt(
    const char* header_utf8,
    const char* initial_utf8,
    int32_t at_cursor,
    uint32_t timeout_ms,
    winctl_prompt_result_t* out
) {
    if (!out) return 0;
    memset(out, 0, sizeof(*out));

    HWND prev = GetForegroundWindow();
    POINT cur = { 0, 0 };
    GetCursorPos(&cur);
    out->prev_hwnd = (uint64_t)(uintptr_t)prev;
    out->cursor_x = cur.x;
    out->cursor_y = cur.y;

    HINSTANCE hinst = GetModuleHandleW(NULL);
    const wchar_t* cls = L"WinCtlPromptBarClass";
    WNDCLASSW wc;
    memset(&wc, 0, sizeof(wc));
    wc.lpfnWndProc = prompt_wndproc;
    wc.hInstance = hinst;
    wc.hCursor = LoadCursorW(NULL, IDC_ARROW);
    wc.lpszClassName = cls;
    RegisterClassW(&wc);

    prompt_state_t st;
    memset(&st, 0, sizeof(st));
    utf8_to_wide(header_utf8 && header_utf8[0] ? header_utf8 : "winctl prompt", st.header, 256);
    st.br_bg = CreateSolidBrush(RGB(18, 22, 30));
    st.br_edit = CreateSolidBrush(RGB(24, 30, 41));
    st.font_hdr = CreateFontW(-12, 0, 0, 0, FW_SEMIBOLD, FALSE, FALSE, FALSE,
                              DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS,
                              CLEARTYPE_QUALITY, DEFAULT_PITCH, L"Segoe UI");
    st.font_edit = CreateFontW(-17, 0, 0, 0, FW_NORMAL, FALSE, FALSE, FALSE,
                               DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS,
                               CLEARTYPE_QUALITY, DEFAULT_PITCH, L"Segoe UI");
    st.font_hint = CreateFontW(-11, 0, 0, 0, FW_NORMAL, FALSE, FALSE, FALSE,
                               DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS,
                               CLEARTYPE_QUALITY, DEFAULT_PITCH, L"Segoe UI");

    int w = 580, h = 76;
    RECT work;
    SystemParametersInfoW(SPI_GETWORKAREA, 0, &work, 0);
    int x = at_cursor ? (cur.x - w / 2) : (work.left + (work.right - work.left - w) / 2);
    int y = at_cursor ? (cur.y - h / 2) : (work.top + (work.bottom - work.top) / 4);
    if (x < work.left + 12) x = work.left + 12;
    if (y < work.top + 12) y = work.top + 12;
    if (x + w > work.right - 12) x = work.right - w - 12;
    if (y + h > work.bottom - 12) y = work.bottom - h - 12;

    HWND hwnd = CreateWindowExW(
        WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED,
        cls, L"winctl prompt",
        WS_POPUP,
        x, y, w, h,
        NULL, NULL, hinst, &st
    );
    if (!hwnd) {
        DeleteObject(st.br_bg); DeleteObject(st.br_edit);
        DeleteObject(st.font_hdr); DeleteObject(st.font_edit); DeleteObject(st.font_hint);
        return 0;
    }
    st.hwnd = hwnd;
    SetLayeredWindowAttributes(hwnd, 0, 224, LWA_ALPHA);
    apply_dwm_dark_round(hwnd);

    wchar_t winit[1024] = {0};
    if (initial_utf8) utf8_to_wide(initial_utf8, winit, 1024);

    st.edit = CreateWindowExW(
        0, L"EDIT", winit,
        WS_CHILD | WS_VISIBLE | ES_AUTOHSCROLL,
        14, 32, w - 28, 30,
        hwnd, (HMENU)101, hinst, NULL
    );
    SendMessageW(st.edit, WM_SETFONT, (WPARAM)st.font_edit, TRUE);
    SetWindowLongPtrW(st.edit, GWLP_USERDATA, (LONG_PTR)&st);
    st.orig_edit_proc = (WNDPROC)SetWindowLongPtrW(st.edit, GWLP_WNDPROC, (LONG_PTR)prompt_edit_subclass);

    ShowWindow(hwnd, SW_SHOW);
    /* Reliably acquire keyboard focus even when triggered from background hotkey or NOACTIVATE indicator */
    DWORD fg_tid = prev ? GetWindowThreadProcessId(prev, NULL) : 0;
    DWORD my_tid = GetCurrentThreadId();
    int attached = 0;
    if (fg_tid != 0 && fg_tid != my_tid) {
        attached = AttachThreadInput(my_tid, fg_tid, TRUE) ? 1 : 0;
    }
    BringWindowToTop(hwnd);
    SetForegroundWindow(hwnd);
    SetActiveWindow(hwnd);
    SetFocus(st.edit);
    if (attached) {
        AttachThreadInput(my_tid, fg_tid, FALSE);
    }
    SendMessageW(st.edit, EM_SETSEL, 0, -1);

    if (timeout_ms > 0) SetTimer(hwnd, 2, timeout_ms, NULL);

    MSG msg;
    while (GetMessageW(&msg, NULL, 0, 0) > 0) {
        TranslateMessage(&msg);
        DispatchMessageW(&msg);
    }

    if (prev && IsWindow(prev)) SetForegroundWindow(prev);

    out->submitted = st.submitted;
    snprintf(out->text, sizeof(out->text), "%s", st.out_text);

    DeleteObject(st.br_bg); DeleteObject(st.br_edit);
    DeleteObject(st.font_hdr); DeleteObject(st.font_edit); DeleteObject(st.font_hint);
    return 1;
}

/* ============================================================================
 * 3. ANYWHERE SKETCH (LIVE PER-PIXEL TRANSPARENT UpdateLayeredWindow OVERLAY)
 * ============================================================================ */

#define MAX_STROKES 128
#define MAX_PTS     512

typedef struct sketch_stroke {
    int32_t  kind;  /* 0=freehand, 1=rect, 2=arrow */
    COLORREF color;
    int32_t  width;
    int32_t  count;
    POINT    pts[MAX_PTS];
} sketch_stroke_t;

typedef struct winctl_sketch_result {
    int32_t  committed;     /* 0=cancel, 1=enter, 2=tab (chain prompt) */
    int32_t  stroke_count;
    int32_t  crop_x, crop_y, crop_w, crop_h;
    int32_t  vscreen_x, vscreen_y, vscreen_w, vscreen_h;
    uint8_t* rgba_buf;      /* caller frees via winctl_overlay_free_buf */
    uint32_t out_w, out_h;
} winctl_sketch_result_t;

typedef struct sketch_state {
    int        vx, vy, vw, vh;
    HDC        mem_dc;
    HBITMAP    layer_bm;
    HGDIOBJ    old_bm;
    uint32_t*  layer_px;
    int        drawing;
    COLORREF   cur_color;
    int        cur_width;
    int        stroke_count;
    sketch_stroke_t* strokes;
    int32_t    committed;
    HFONT      font_hud;
} sketch_state_t;

static void draw_strokes_to_argb(uint32_t* px, int w, int h, const sketch_state_t* st, uint8_t alpha) {
    for (int i = 0; i < st->stroke_count; i++) {
        const sketch_stroke_t* s = &st->strokes[i];
        if (s->count < 2) continue;
        uint32_t col = premul_bgra(GetRValue(s->color), GetGValue(s->color), GetBValue(s->color), alpha);
        int rad = s->width / 2;
        if (rad < 1) rad = 1;
        if (s->kind == 0) {
            for (int j = 1; j < s->count; j++) {
                draw_line_px(px, w, h, s->pts[j - 1].x, s->pts[j - 1].y, s->pts[j].x, s->pts[j].y, rad, col);
            }
        } else if (s->kind == 1) {
            POINT a = s->pts[0], b = s->pts[s->count - 1];
            draw_rect_border_px(px, w, h, a.x, a.y, b.x, b.y, s->width, col);
        } else if (s->kind == 2) {
            POINT a = s->pts[0], b = s->pts[s->count - 1];
            draw_arrow_px(px, w, h, a, b, rad, col);
        }
    }
}

static void sketch_redraw(HWND hwnd, sketch_state_t* st) {
    if (!st || !st->layer_px) return;
    /* alpha=1/255: 99.6% live transparent desktop underneath, still captures mouse drag */
    fill_px(st->layer_px, st->vw, st->vh, premul_bgra(0, 0, 0, 1));
    draw_strokes_to_argb(st->layer_px, st->vw, st->vh, st, 245);

    /* Auto-sized compact pill at top center (zero text clipping) */
    const wchar_t* hint = L"Sketch  |  Drag ink  |  Shift box  |  Alt arrow  |  1-4 color  |  Z undo  |  Enter save  |  Tab prompt  |  Esc";
    int pw = measure_text_w(st->mem_dc, st->font_hud, hint) + 28;
    int ph = 26;
    int px0 = (st->vw - pw) / 2;
    draw_label_pill(
        st->mem_dc, st->layer_px, st->vw, st->vh,
        px0, 12, px0 + pw, 12 + ph,
        196, st->cur_color, st->font_hud,
        hint
    );
    push_layered(hwnd, st->mem_dc, st->vx, st->vy, st->vw, st->vh);
}

static LRESULT CALLBACK sketch_wndproc(HWND hwnd, UINT msg, WPARAM wp, LPARAM lp) {
    sketch_state_t* st = (sketch_state_t*)GetWindowLongPtrW(hwnd, GWLP_USERDATA);
    switch (msg) {
        case WM_NCCREATE: {
            CREATESTRUCTW* cs = (CREATESTRUCTW*)lp;
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, (LONG_PTR)cs->lpCreateParams);
            return TRUE;
        }
        case WM_LBUTTONDOWN:
            if (st && st->stroke_count < MAX_STROKES) {
                SetCapture(hwnd);
                st->drawing = 1;
                sketch_stroke_t* s = &st->strokes[st->stroke_count++];
                s->color = st->cur_color;
                s->width = st->cur_width;
                if (GetKeyState(VK_SHIFT) & 0x8000) s->kind = 1;
                else if (GetKeyState(VK_MENU) & 0x8000) s->kind = 2;
                else s->kind = 0;
                POINT pt = { GET_X_LPARAM(lp), GET_Y_LPARAM(lp) };
                s->pts[0] = pt;
                s->pts[1] = pt;
                s->count = 2;
                sketch_redraw(hwnd, st);
            }
            return 0;
        case WM_MOUSEMOVE:
            if (st && st->drawing && st->stroke_count > 0) {
                sketch_stroke_t* s = &st->strokes[st->stroke_count - 1];
                POINT pt = { GET_X_LPARAM(lp), GET_Y_LPARAM(lp) };
                if (s->kind == 0) {
                    if (s->count < MAX_PTS) s->pts[s->count++] = pt;
                } else {
                    s->pts[1] = pt;
                    s->count = 2;
                }
                sketch_redraw(hwnd, st);
            }
            return 0;
        case WM_LBUTTONUP:
            if (st && st->drawing) {
                st->drawing = 0;
                ReleaseCapture();
                sketch_redraw(hwnd, st);
            }
            return 0;
        case WM_KEYDOWN:
            if (!st) return 0;
            if (wp == VK_ESCAPE) { st->committed = 0; DestroyWindow(hwnd); }
            else if (wp == VK_RETURN) { st->committed = 1; DestroyWindow(hwnd); }
            else if (wp == VK_TAB) { st->committed = 2; DestroyWindow(hwnd); }
            else if (wp == 'Z' && st->stroke_count > 0) { st->stroke_count--; sketch_redraw(hwnd, st); }
            else if (wp == 'C') { st->stroke_count = 0; sketch_redraw(hwnd, st); }
            else if (wp == '1') { st->cur_color = RGB(232, 93, 117); sketch_redraw(hwnd, st); }
            else if (wp == '2') { st->cur_color = RGB(234, 179, 8); sketch_redraw(hwnd, st); }
            else if (wp == '3') { st->cur_color = RGB(56, 189, 248); sketch_redraw(hwnd, st); }
            else if (wp == '4') { st->cur_color = RGB(52, 211, 153); sketch_redraw(hwnd, st); }
            return 0;
        case WM_TIMER:
            if (st) st->committed = 0;
            DestroyWindow(hwnd);
            return 0;
        case WM_DESTROY:
            PostQuitMessage(0);
            return 0;
        default:
            return DefWindowProcW(hwnd, msg, wp, lp);
    }
}

static uint8_t* crop_bgra_to_rgba(
    const uint8_t* bgra_bits, int full_w, int full_h,
    int cx, int cy, int cw, int ch
) {
    if (!bgra_bits || cw <= 0 || ch <= 0) return NULL;
    if (cx < 0) cx = 0;
    if (cy < 0) cy = 0;
    if (cx + cw > full_w) cw = full_w - cx;
    if (cy + ch > full_h) ch = full_h - cy;
    uint8_t* out = (uint8_t*)malloc((size_t)cw * (size_t)ch * 4);
    if (!out) return NULL;
    for (int y = 0; y < ch; y++) {
        const uint8_t* src = bgra_bits + ((size_t)(cy + y) * (size_t)full_w + (size_t)cx) * 4;
        uint8_t* dst = out + ((size_t)y * (size_t)cw) * 4;
        for (int x = 0; x < cw; x++) {
            dst[x * 4 + 0] = src[x * 4 + 2];
            dst[x * 4 + 1] = src[x * 4 + 1];
            dst[x * 4 + 2] = src[x * 4 + 0];
            dst[x * 4 + 3] = 255;
        }
    }
    return out;
}

void winctl_overlay_free_buf(uint8_t* ptr) {
    free(ptr);
}

int32_t winctl_overlay_sketch(
    int32_t full_screen,
    int32_t padding,
    uint32_t timeout_ms,
    winctl_sketch_result_t* out
) {
    if (!out) return 0;
    memset(out, 0, sizeof(*out));

    int vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
    int vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
    int vw = GetSystemMetrics(SM_CXVIRTUALSCREEN);
    int vh = GetSystemMetrics(SM_CYVIRTUALSCREEN);
    if (vw <= 0 || vh <= 0) return 0;

    sketch_state_t st;
    memset(&st, 0, sizeof(st));
    st.vx = vx; st.vy = vy; st.vw = vw; st.vh = vh;
    st.cur_color = RGB(232, 93, 117);
    st.cur_width = 3;
    st.strokes = (sketch_stroke_t*)calloc(MAX_STROKES, sizeof(sketch_stroke_t));
    if (!st.strokes) return 0;

    HDC sdc = GetDC(NULL);
    st.mem_dc = CreateCompatibleDC(sdc);
    ReleaseDC(NULL, sdc);
    st.layer_bm = create_argb_dib(vw, vh, &st.layer_px);
    st.old_bm = SelectObject(st.mem_dc, st.layer_bm);
    st.font_hud = CreateFontW(-12, 0, 0, 0, FW_NORMAL, FALSE, FALSE, FALSE,
                              DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS,
                              CLEARTYPE_QUALITY, DEFAULT_PITCH, L"Segoe UI");

    HINSTANCE hinst = GetModuleHandleW(NULL);
    const wchar_t* cls = L"WinCtlSketchLayeredClass";
    WNDCLASSW wc;
    memset(&wc, 0, sizeof(wc));
    wc.lpfnWndProc = sketch_wndproc;
    wc.hInstance = hinst;
    wc.hCursor = LoadCursorW(NULL, IDC_CROSS);
    wc.lpszClassName = cls;
    RegisterClassW(&wc);

    HWND hwnd = CreateWindowExW(
        WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED,
        cls, L"winctl sketch",
        WS_POPUP,
        vx, vy, vw, vh,
        NULL, NULL, hinst, &st
    );
    if (hwnd) {
        ShowWindow(hwnd, SW_SHOW);
        SetForegroundWindow(hwnd);
        sketch_redraw(hwnd, &st);
        if (timeout_ms > 0) SetTimer(hwnd, 3, timeout_ms, NULL);

        MSG msg;
        while (GetMessageW(&msg, NULL, 0, 0) > 0) {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    out->committed = st.committed;
    out->stroke_count = st.stroke_count;
    out->vscreen_x = vx; out->vscreen_y = vy; out->vscreen_w = vw; out->vscreen_h = vh;

    if (st.committed > 0) {
        /* Overlay is destroyed; capture clean live desktop and composite strokes onto it */
        uint8_t* bg_bits = NULL;
        HBITMAP bg_bm = capture_vscreen_dib(vx, vy, vw, vh, &bg_bits);
        if (bg_bm && bg_bits) {
            draw_strokes_to_argb((uint32_t*)bg_bits, vw, vh, &st, 255);
            int cx = 0, cy = 0, cw = vw, ch = vh;
            if (!full_screen && st.stroke_count > 0) {
                int minx = vw, miny = vh, maxx = 0, maxy = 0;
                for (int i = 0; i < st.stroke_count; i++) {
                    for (int j = 0; j < st.strokes[i].count; j++) {
                        POINT p = st.strokes[i].pts[j];
                        if (p.x < minx) minx = p.x;
                        if (p.y < miny) miny = p.y;
                        if (p.x > maxx) maxx = p.x;
                        if (p.y > maxy) maxy = p.y;
                    }
                }
                int pad = padding > 0 ? padding : 48;
                cx = (minx - pad < 0) ? 0 : (minx - pad);
                cy = (miny - pad < 0) ? 0 : (miny - pad);
                int rx = (maxx + pad > vw) ? vw : (maxx + pad);
                int ry = (maxy + pad > vh) ? vh : (maxy + pad);
                cw = (rx - cx > 16) ? (rx - cx) : 16;
                ch = (ry - cy > 16) ? (ry - cy) : 16;
            }
            out->crop_x = vx + cx;
            out->crop_y = vy + cy;
            out->crop_w = cw;
            out->crop_h = ch;
            out->out_w = (uint32_t)cw;
            out->out_h = (uint32_t)ch;
            out->rgba_buf = crop_bgra_to_rgba(bg_bits, vw, vh, cx, cy, cw, ch);
            DeleteObject(bg_bm);
        }
    }

    SelectObject(st.mem_dc, st.old_bm);
    DeleteObject(st.layer_bm);
    DeleteDC(st.mem_dc);
    DeleteObject(st.font_hud);
    free(st.strokes);
    return 1;
}

/* ============================================================================
 * 4. ANYWHERE SNIP (LIVE TRANSLUCENT VEIL + CLEAR SELECTION WINDOW)
 * ============================================================================ */

typedef struct snip_state {
    int       vx, vy, vw, vh;
    HDC       mem_dc;
    HBITMAP   layer_bm;
    HGDIOBJ   old_bm;
    uint32_t* layer_px;
    int       dragging;
    POINT     p0, p1;
    int32_t   committed;
    HFONT     font_hud;
} snip_state_t;

static void snip_redraw(HWND hwnd, snip_state_t* st) {
    if (!st || !st->layer_px) return;
    /* Subtle 20% translucent veil over live screen */
    fill_px(st->layer_px, st->vw, st->vh, premul_bgra(8, 12, 18, 52));

    if (st->dragging) {
        int l = st->p0.x < st->p1.x ? st->p0.x : st->p1.x;
        int t = st->p0.y < st->p1.y ? st->p0.y : st->p1.y;
        int r = st->p0.x > st->p1.x ? st->p0.x : st->p1.x;
        int b = st->p0.y > st->p1.y ? st->p0.y : st->p1.y;
        /* Crystal-clear live window inside selection */
        fill_rect_px(st->layer_px, st->vw, st->vh, l, t, r, b, premul_bgra(0, 0, 0, 1));
        draw_rect_border_px(st->layer_px, st->vw, st->vh, l, t, r, b, 2, premul_bgra(56, 189, 248, 240));
        wchar_t dim[48];
        swprintf(dim, 48, L"%d x %d", r - l, b - t);
        int ty = (t - 26 > 4) ? (t - 26) : (t + 6);
        draw_label_pill(st->mem_dc, st->layer_px, st->vw, st->vh,
                        l, ty, l + 88, ty + 22, 204, RGB(56, 189, 248), st->font_hud, dim);
    } else {
        const wchar_t* hint = L"Snip  |  Drag region  |  Esc cancel";
        int pw = measure_text_w(st->mem_dc, st->font_hud, hint) + 28;
        int ph = 26;
        int px0 = (st->vw - pw) / 2;
        draw_label_pill(st->mem_dc, st->layer_px, st->vw, st->vh,
                        px0, 12, px0 + pw, 12 + ph, 196, RGB(56, 189, 248), st->font_hud,
                        hint);
    }
    push_layered(hwnd, st->mem_dc, st->vx, st->vy, st->vw, st->vh);
}

static LRESULT CALLBACK snip_wndproc(HWND hwnd, UINT msg, WPARAM wp, LPARAM lp) {
    snip_state_t* st = (snip_state_t*)GetWindowLongPtrW(hwnd, GWLP_USERDATA);
    switch (msg) {
        case WM_NCCREATE: {
            CREATESTRUCTW* cs = (CREATESTRUCTW*)lp;
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, (LONG_PTR)cs->lpCreateParams);
            return TRUE;
        }
        case WM_LBUTTONDOWN:
            if (st) {
                SetCapture(hwnd);
                st->dragging = 1;
                st->p0.x = GET_X_LPARAM(lp); st->p0.y = GET_Y_LPARAM(lp);
                st->p1 = st->p0;
                snip_redraw(hwnd, st);
            }
            return 0;
        case WM_MOUSEMOVE:
            if (st && st->dragging) {
                st->p1.x = GET_X_LPARAM(lp); st->p1.y = GET_Y_LPARAM(lp);
                snip_redraw(hwnd, st);
            }
            return 0;
        case WM_LBUTTONUP:
            if (st && st->dragging) {
                st->dragging = 0;
                ReleaseCapture();
                st->p1.x = GET_X_LPARAM(lp); st->p1.y = GET_Y_LPARAM(lp);
                if (abs(st->p1.x - st->p0.x) >= 8 && abs(st->p1.y - st->p0.y) >= 8) {
                    st->committed = 1;
                    DestroyWindow(hwnd);
                }
            }
            return 0;
        case WM_KEYDOWN:
            if (wp == VK_ESCAPE && st) { st->committed = 0; DestroyWindow(hwnd); }
            return 0;
        case WM_TIMER:
            if (st) st->committed = 0;
            DestroyWindow(hwnd);
            return 0;
        case WM_DESTROY:
            PostQuitMessage(0);
            return 0;
        default:
            return DefWindowProcW(hwnd, msg, wp, lp);
    }
}

int32_t winctl_overlay_snip(uint32_t timeout_ms, winctl_sketch_result_t* out) {
    if (!out) return 0;
    memset(out, 0, sizeof(*out));
    int vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
    int vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
    int vw = GetSystemMetrics(SM_CXVIRTUALSCREEN);
    int vh = GetSystemMetrics(SM_CYVIRTUALSCREEN);
    if (vw <= 0 || vh <= 0) return 0;

    snip_state_t st;
    memset(&st, 0, sizeof(st));
    st.vx = vx; st.vy = vy; st.vw = vw; st.vh = vh;
    HDC sdc = GetDC(NULL);
    st.mem_dc = CreateCompatibleDC(sdc);
    ReleaseDC(NULL, sdc);
    st.layer_bm = create_argb_dib(vw, vh, &st.layer_px);
    st.old_bm = SelectObject(st.mem_dc, st.layer_bm);
    st.font_hud = CreateFontW(-12, 0, 0, 0, FW_NORMAL, FALSE, FALSE, FALSE,
                              DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS,
                              CLEARTYPE_QUALITY, DEFAULT_PITCH, L"Segoe UI");

    HINSTANCE hinst = GetModuleHandleW(NULL);
    const wchar_t* cls = L"WinCtlSnipLayeredClass";
    WNDCLASSW wc;
    memset(&wc, 0, sizeof(wc));
    wc.lpfnWndProc = snip_wndproc;
    wc.hInstance = hinst;
    wc.hCursor = LoadCursorW(NULL, IDC_CROSS);
    wc.lpszClassName = cls;
    RegisterClassW(&wc);

    HWND hwnd = CreateWindowExW(
        WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED,
        cls, L"winctl snip",
        WS_POPUP,
        vx, vy, vw, vh,
        NULL, NULL, hinst, &st
    );
    if (hwnd) {
        ShowWindow(hwnd, SW_SHOW);
        SetForegroundWindow(hwnd);
        snip_redraw(hwnd, &st);
        if (timeout_ms > 0) SetTimer(hwnd, 4, timeout_ms, NULL);
        MSG msg;
        while (GetMessageW(&msg, NULL, 0, 0) > 0) {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    out->committed = st.committed;
    out->vscreen_x = vx; out->vscreen_y = vy; out->vscreen_w = vw; out->vscreen_h = vh;
    if (st.committed) {
        uint8_t* bg_bits = NULL;
        HBITMAP bg_bm = capture_vscreen_dib(vx, vy, vw, vh, &bg_bits);
        if (bg_bm && bg_bits) {
            int l = st.p0.x < st.p1.x ? st.p0.x : st.p1.x;
            int t = st.p0.y < st.p1.y ? st.p0.y : st.p1.y;
            int w = abs(st.p1.x - st.p0.x);
            int h = abs(st.p1.y - st.p0.y);
            out->crop_x = vx + l; out->crop_y = vy + t; out->crop_w = w; out->crop_h = h;
            out->out_w = (uint32_t)w; out->out_h = (uint32_t)h;
            out->rgba_buf = crop_bgra_to_rgba(bg_bits, vw, vh, l, t, w, h);
            DeleteObject(bg_bm);
        }
    }

    SelectObject(st.mem_dc, st.old_bm);
    DeleteObject(st.layer_bm);
    DeleteDC(st.mem_dc);
    DeleteObject(st.font_hud);
    return 1;
}

/* ============================================================================
 * 5. ANYWHERE EYEDROPPER (LIVE TRANSPARENT OVERLAY + FLOATING SWATCH BADGE)
 * ============================================================================ */

typedef struct winctl_pick_result {
    int32_t  committed;
    int32_t  x, y;
    uint8_t  r, g, b;
    char     hex[16];
    uint64_t hwnd;
    char     title[256];
} winctl_pick_result_t;

typedef struct pick_state {
    int       vx, vy, vw, vh;
    HDC       mem_dc;
    HBITMAP   layer_bm;
    HGDIOBJ   old_bm;
    uint32_t* layer_px;
    HBITMAP   sample_bm;
    uint8_t*  sample_bits;
    POINT     cur;
    int32_t   committed;
    HFONT     font_hud;
} pick_state_t;

static void pick_redraw(HWND hwnd, pick_state_t* st) {
    if (!st || !st->layer_px || !st->sample_bits) return;
    fill_px(st->layer_px, st->vw, st->vh, premul_bgra(0, 0, 0, 1));

    int px = st->cur.x < 0 ? 0 : (st->cur.x >= st->vw ? st->vw - 1 : st->cur.x);
    int py = st->cur.y < 0 ? 0 : (st->cur.y >= st->vh ? st->vh - 1 : st->cur.y);
    const uint8_t* p = st->sample_bits + ((size_t)py * (size_t)st->vw + (size_t)px) * 4;
    uint8_t b = p[0], g = p[1], r = p[2];

    /* Subtle 11px crosshair reticle at sampled pixel */
    uint32_t ret = premul_bgra(236, 241, 247, 210);
    fill_rect_px(st->layer_px, st->vw, st->vh, px - 6, py, px - 1, py + 1, ret);
    fill_rect_px(st->layer_px, st->vw, st->vh, px + 2, py, px + 7, py + 1, ret);
    fill_rect_px(st->layer_px, st->vw, st->vh, px, py - 6, px + 1, py - 1, ret);
    fill_rect_px(st->layer_px, st->vw, st->vh, px, py + 2, px + 1, py + 7, ret);

    wchar_t label[64];
    swprintf(label, 64, L"     #%02X%02X%02X  (%d,%d)", r, g, b, st->vx + px, st->vy + py);
    int bw = measure_text_w(st->mem_dc, st->font_hud, label) + 28;
    int bx = px + 18;
    int by = py + 18;
    if (bx + bw > st->vw) bx = px - bw - 14;
    if (by + 36 > st->vh) by = py - 46;

    draw_label_pill(st->mem_dc, st->layer_px, st->vw, st->vh,
                    bx, by, bx + bw, by + 30, 212, RGB(78, 92, 114), st->font_hud, label);
    fill_rect_px(st->layer_px, st->vw, st->vh, bx + 8, by + 6, bx + 26, by + 24, premul_bgra(r, g, b, 255));
    draw_rect_border_px(st->layer_px, st->vw, st->vh, bx + 8, by + 6, bx + 26, by + 24, 1, premul_bgra(220, 226, 234, 220));

    push_layered(hwnd, st->mem_dc, st->vx, st->vy, st->vw, st->vh);
}

static LRESULT CALLBACK pick_wndproc(HWND hwnd, UINT msg, WPARAM wp, LPARAM lp) {
    pick_state_t* st = (pick_state_t*)GetWindowLongPtrW(hwnd, GWLP_USERDATA);
    switch (msg) {
        case WM_NCCREATE: {
            CREATESTRUCTW* cs = (CREATESTRUCTW*)lp;
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, (LONG_PTR)cs->lpCreateParams);
            return TRUE;
        }
        case WM_MOUSEMOVE:
            if (st) {
                st->cur.x = GET_X_LPARAM(lp); st->cur.y = GET_Y_LPARAM(lp);
                pick_redraw(hwnd, st);
            }
            return 0;
        case WM_LBUTTONUP:
            if (st) {
                st->cur.x = GET_X_LPARAM(lp); st->cur.y = GET_Y_LPARAM(lp);
                st->committed = 1;
                DestroyWindow(hwnd);
            }
            return 0;
        case WM_KEYDOWN:
            if (wp == VK_ESCAPE && st) { st->committed = 0; DestroyWindow(hwnd); }
            else if (wp == VK_RETURN && st) { st->committed = 1; DestroyWindow(hwnd); }
            return 0;
        case WM_TIMER:
            if (st) st->committed = 0;
            DestroyWindow(hwnd);
            return 0;
        case WM_DESTROY:
            PostQuitMessage(0);
            return 0;
        default:
            return DefWindowProcW(hwnd, msg, wp, lp);
    }
}

int32_t winctl_overlay_pick(int32_t copy_hex, uint32_t timeout_ms, winctl_pick_result_t* out) {
    if (!out) return 0;
    memset(out, 0, sizeof(*out));
    int vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
    int vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
    int vw = GetSystemMetrics(SM_CXVIRTUALSCREEN);
    int vh = GetSystemMetrics(SM_CYVIRTUALSCREEN);
    if (vw <= 0 || vh <= 0) return 0;

    pick_state_t st;
    memset(&st, 0, sizeof(st));
    st.vx = vx; st.vy = vy; st.vw = vw; st.vh = vh;
    GetCursorPos(&st.cur);
    st.cur.x -= vx; st.cur.y -= vy;
    st.sample_bm = capture_vscreen_dib(vx, vy, vw, vh, &st.sample_bits);
    HDC sdc = GetDC(NULL);
    st.mem_dc = CreateCompatibleDC(sdc);
    ReleaseDC(NULL, sdc);
    st.layer_bm = create_argb_dib(vw, vh, &st.layer_px);
    st.old_bm = SelectObject(st.mem_dc, st.layer_bm);
    st.font_hud = CreateFontW(-12, 0, 0, 0, FW_NORMAL, FALSE, FALSE, FALSE,
                              DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS,
                              CLEARTYPE_QUALITY, DEFAULT_PITCH, L"Cascadia Mono");

    HINSTANCE hinst = GetModuleHandleW(NULL);
    const wchar_t* cls = L"WinCtlPickLayeredClass";
    WNDCLASSW wc;
    memset(&wc, 0, sizeof(wc));
    wc.lpfnWndProc = pick_wndproc;
    wc.hInstance = hinst;
    wc.hCursor = LoadCursorW(NULL, IDC_CROSS);
    wc.lpszClassName = cls;
    RegisterClassW(&wc);

    HWND hwnd = CreateWindowExW(
        WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED,
        cls, L"winctl pick",
        WS_POPUP,
        vx, vy, vw, vh,
        NULL, NULL, hinst, &st
    );
    if (hwnd) {
        ShowWindow(hwnd, SW_SHOW);
        SetForegroundWindow(hwnd);
        pick_redraw(hwnd, &st);
        if (timeout_ms > 0) SetTimer(hwnd, 5, timeout_ms, NULL);
        MSG msg;
        while (GetMessageW(&msg, NULL, 0, 0) > 0) {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    out->committed = st.committed;
    if (st.committed && st.sample_bits) {
        int px = st.cur.x < 0 ? 0 : (st.cur.x >= vw ? vw - 1 : st.cur.x);
        int py = st.cur.y < 0 ? 0 : (st.cur.y >= vh ? vh - 1 : st.cur.y);
        const uint8_t* p = st.sample_bits + ((size_t)py * (size_t)vw + (size_t)px) * 4;
        out->x = vx + px;
        out->y = vy + py;
        out->b = p[0]; out->g = p[1]; out->r = p[2];
        snprintf(out->hex, sizeof(out->hex), "#%02X%02X%02X", out->r, out->g, out->b);

        POINT spt = { out->x, out->y };
        HWND under = WindowFromPoint(spt);
        if (under) {
            HWND root = GetAncestor(under, GA_ROOT);
            if (root) under = root;
            out->hwnd = (uint64_t)(uintptr_t)under;
            wchar_t wt[256] = {0};
            GetWindowTextW(under, wt, 256);
            wide_to_utf8(wt, out->title, sizeof(out->title));
        }
        if (copy_hex) copy_utf8_to_clipboard(NULL, out->hex);
    }

    SelectObject(st.mem_dc, st.old_bm);
    DeleteObject(st.layer_bm);
    DeleteDC(st.mem_dc);
    if (st.sample_bm) DeleteObject(st.sample_bm);
    DeleteObject(st.font_hud);
    return 1;
}

/* ============================================================================
 * 6. GLOBAL HOTKEY PUMP (RegisterHotKey message loop -> Rust callback)
 * ============================================================================ */

typedef struct winctl_hotkey_spec {
    int32_t  id;
    uint32_t modifiers;
    uint32_t vk;
} winctl_hotkey_spec_t;

typedef void (*winctl_hotkey_cb)(int32_t id, void* user_data);

typedef struct winctl_hotkey_pump {
    HANDLE               thread;
    DWORD                tid;
    HANDLE               ready;
    winctl_hotkey_spec_t specs[16];
    uint32_t             count;
    uint32_t             registered;
    winctl_hotkey_cb     cb;
    void*                user_data;
} winctl_hotkey_pump_t;

static DWORD WINAPI hotkey_thread_main(LPVOID param) {
    winctl_hotkey_pump_t* p = (winctl_hotkey_pump_t*)param;
    MSG msg;
    PeekMessageW(&msg, NULL, WM_USER, WM_USER, PM_NOREMOVE);

    for (uint32_t i = 0; i < p->count; i++) {
        if (RegisterHotKey(NULL, p->specs[i].id, p->specs[i].modifiers | MOD_NOREPEAT, p->specs[i].vk)) {
            p->registered++;
        }
    }
    SetEvent(p->ready);

    while (GetMessageW(&msg, NULL, 0, 0) > 0) {
        if (msg.message == WM_HOTKEY && p->cb) {
            p->cb((int32_t)msg.wParam, p->user_data);
        }
    }

    for (uint32_t i = 0; i < p->count; i++) {
        UnregisterHotKey(NULL, p->specs[i].id);
    }
    return 0;
}

winctl_hotkey_pump_t* winctl_hotkey_start(
    const winctl_hotkey_spec_t* specs,
    uint32_t count,
    winctl_hotkey_cb cb,
    void* user_data,
    uint32_t* out_registered
) {
    if (!specs || count == 0 || !cb) return NULL;
    if (count > 16) count = 16;
    winctl_hotkey_pump_t* p = (winctl_hotkey_pump_t*)calloc(1, sizeof(winctl_hotkey_pump_t));
    if (!p) return NULL;
    memcpy(p->specs, specs, count * sizeof(winctl_hotkey_spec_t));
    p->count = count;
    p->cb = cb;
    p->user_data = user_data;
    p->ready = CreateEventW(NULL, TRUE, FALSE, NULL);
    p->thread = CreateThread(NULL, 0, hotkey_thread_main, p, 0, &p->tid);
    if (!p->thread) {
        CloseHandle(p->ready);
        free(p);
        return NULL;
    }
    WaitForSingleObject(p->ready, 3000);
    CloseHandle(p->ready);
    p->ready = NULL;
    if (out_registered) *out_registered = p->registered;
    return p;
}

void winctl_hotkey_stop(winctl_hotkey_pump_t* p) {
    if (!p) return;
    if (p->thread) {
        PostThreadMessageW(p->tid, WM_QUIT, 0, 0);
        WaitForSingleObject(p->thread, 3000);
        CloseHandle(p->thread);
    }
    free(p);
}
