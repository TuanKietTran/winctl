#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <windowsx.h>
#include <shellapi.h>
#include <commdlg.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <math.h>

#define IND_W 116
#define IND_H 116

#define WM_WINCTL_TRAY (WM_APP + 42)
#define TRAY_UID       0x5743

/* Menu IDs */
#define IDM_ACT_PROMPT      1001
#define IDM_ACT_SKETCH      1002
#define IDM_ACT_SNIP        1003
#define IDM_ACT_PICK        1004
#define IDM_ACT_STATUS_HUD  1005

#define IDM_STYLE_MAMBO     1100
#define IDM_STYLE_CRAB      1101
#define IDM_STYLE_ORB       1102
#define IDM_STYLE_CODE      1103
#define IDM_TOGGLE_VISIBLE  1110
#define IDM_SPIN_SWAY       1120
#define IDM_SPIN_TURN       1121
#define IDM_SPIN_FRONT      1122
#define IDM_FORM_FULL       1130
#define IDM_FORM_CHIBI      1131
#define IDM_FORM_BUST       1132
#define IDM_MODEL_LOAD      1135

#define IDM_SET_CONFIG_DIR  1201
#define IDM_SET_LOGS        1202
#define IDM_SET_SOUND       1203
#define IDM_SET_DISPLAY     1204
#define IDM_SET_WIFI        1205
#define IDM_SET_ETHERNET    1206
#define IDM_EXIT            1299

#define IDM_HND_AUTO        1400
#define IDM_HND_NONE        1401
#define IDM_HND_FIRST       1410
#define IDM_HND_MAX         32

typedef void (*winctl_ind_action_cb)(int32_t action_id, void* user_data);
typedef void (*winctl_ind_query_handlers_cb)(char* out_buf, int32_t out_cap);
typedef void (*winctl_ind_select_handler_cb)(const char* name_utf8);
typedef void (*winctl_ind_model_cb)(int32_t form_mode, const char* path_utf8, void* user_data);

static winctl_ind_query_handlers_cb  g_query_handlers_cb  = NULL;
static winctl_ind_select_handler_cb  g_select_handler_cb  = NULL;
static winctl_ind_model_cb           g_model_cb           = NULL;
static void*                         g_model_ud           = NULL;

void winctl_indicator_set_handler_hooks(
    winctl_ind_query_handlers_cb query_cb,
    winctl_ind_select_handler_cb select_cb
) {
    g_query_handlers_cb = query_cb;
    g_select_handler_cb = select_cb;
}

void winctl_indicator_set_model_hook(winctl_ind_model_cb cb, void* user_data) {
    g_model_cb = cb;
    g_model_ud = user_data;
}
typedef void (*winctl_ind_render_cb)(
    uint32_t* bgra_px,
    int32_t w,
    int32_t h,
    int32_t tick,
    int32_t spin_mode,
    void* user_data
);

/* Premultiplied BGRA */
static inline uint32_t pm(uint8_t r, uint8_t g, uint8_t b, uint8_t a) {
    uint32_t pr = ((uint32_t)r * a + 127) / 255;
    uint32_t pg = ((uint32_t)g * a + 127) / 255;
    uint32_t pb = ((uint32_t)b * a + 127) / 255;
    return ((uint32_t)a << 24) | (pr << 16) | (pg << 8) | pb;
}

static inline void blend_px(uint32_t* dst, uint8_t r, uint8_t g, uint8_t b, uint8_t a) {
    if (a == 0) return;
    if (a == 255) {
        *dst = pm(r, g, b, 255);
        return;
    }
    uint32_t d = *dst;
    uint32_t da = (d >> 24) & 0xFF;
    uint32_t dr = (d >> 16) & 0xFF;
    uint32_t dg = (d >> 8) & 0xFF;
    uint32_t db = d & 0xFF;

    uint32_t inv = 255 - a;
    uint32_t sr = (r * a + 127) / 255;
    uint32_t sg = (g * a + 127) / 255;
    uint32_t sb = (b * a + 127) / 255;

    uint32_t oa = a + (da * inv + 127) / 255;
    uint32_t or_ = sr + (dr * inv + 127) / 255;
    uint32_t og = sg + (dg * inv + 127) / 255;
    uint32_t ob = sb + (db * inv + 127) / 255;
    if (oa > 255) oa = 255;
    if (or_ > 255) or_ = 255;
    if (og > 255) og = 255;
    if (ob > 255) ob = 255;
    *dst = (oa << 24) | (or_ << 16) | (og << 8) | ob;
}

static void put_px_buf(uint32_t* px, int bw, int bh, int x, int y, uint8_t r, uint8_t g, uint8_t b, uint8_t a) {
    if (x < 0 || y < 0 || x >= bw || y >= bh) return;
    blend_px(&px[y * bw + x], r, g, b, a);
}

static void put_px(uint32_t* px, int x, int y, uint8_t r, uint8_t g, uint8_t b, uint8_t a) {
    put_px_buf(px, IND_W, IND_H, x, y, r, g, b, a);
}

static void draw_block(uint32_t* px, int ox, int oy, int gx, int gy, int scale, uint8_t r, uint8_t g, uint8_t b, uint8_t a) {
    int x0 = ox + gx * scale;
    int y0 = oy + gy * scale;
    for (int dy = 0; dy < scale; dy++) {
        for (int dx = 0; dx < scale; dx++) {
            put_px(px, x0 + dx, y0 + dy, r, g, b, a);
        }
    }
}

static void draw_soft_disc_buf(uint32_t* px, int bw, int bh, float cx, float cy, float rad, uint8_t r, uint8_t g, uint8_t b, uint8_t a) {
    int x0 = (int)(cx - rad - 2);
    int y0 = (int)(cy - rad - 2);
    int x1 = (int)(cx + rad + 2);
    int y1 = (int)(cy + rad + 2);
    for (int y = y0; y <= y1; y++) {
        for (int x = x0; x <= x1; x++) {
            float d = sqrtf((x - cx) * (x - cx) + (y - cy) * (y - cy));
            if (d <= rad - 0.7f) {
                put_px_buf(px, bw, bh, x, y, r, g, b, a);
            } else if (d < rad + 0.8f) {
                float cov = 1.0f - (d - (rad - 0.7f)) / 1.5f;
                if (cov < 0.0f) cov = 0.0f;
                if (cov > 1.0f) cov = 1.0f;
                put_px_buf(px, bw, bh, x, y, r, g, b, (uint8_t)(a * cov));
            }
        }
    }
}

static void draw_soft_disc(uint32_t* px, float cx, float cy, float rad, uint8_t r, uint8_t g, uint8_t b, uint8_t a) {
    draw_soft_disc_buf(px, IND_W, IND_H, cx, cy, rad, r, g, b, a);
}

static void draw_ring_buf(uint32_t* px, int bw, int bh, float cx, float cy, float rad, float thick, uint8_t r, uint8_t g, uint8_t b, uint8_t a) {
    float half = thick * 0.5f;
    int x0 = (int)(cx - rad - half - 3);
    int y0 = (int)(cy - rad - half - 3);
    int x1 = (int)(cx + rad + half + 3);
    int y1 = (int)(cy + rad + half + 3);
    for (int y = y0; y <= y1; y++) {
        for (int x = x0; x <= x1; x++) {
            float d = fabsf(sqrtf((x - cx) * (x - cx) + (y - cy) * (y - cy)) - rad);
            if (d <= half) {
                put_px_buf(px, bw, bh, x, y, r, g, b, a);
            } else if (d < half + 1.5f) {
                float cov = 1.0f - (d - half) / 1.5f;
                put_px_buf(px, bw, bh, x, y, r, g, b, (uint8_t)(a * cov));
            }
        }
    }
}

static void draw_ring(uint32_t* px, float cx, float cy, float rad, float thick, uint8_t r, uint8_t g, uint8_t b, uint8_t a) {
    draw_ring_buf(px, IND_W, IND_H, cx, cy, rad, thick, r, g, b, a);
}

static void draw_rounded_box(uint32_t* px, int x0, int y0, int x1, int y1, int rad, uint8_t r, uint8_t g, uint8_t b, uint8_t a) {
    for (int y = y0; y < y1; y++) {
        for (int x = x0; x < x1; x++) {
            int dx = 0, dy = 0;
            if (x < x0 + rad) dx = (x0 + rad) - x;
            else if (x >= x1 - rad) dx = x - (x1 - rad - 1);
            if (y < y0 + rad) dy = (y0 + rad) - y;
            else if (y >= y1 - rad) dy = y - (y1 - rad - 1);
            if (dx * dx + dy * dy <= rad * rad) {
                put_px(px, x, y, r, g, b, a);
            }
        }
    }
}

/* Crisp Segoe UI status pill rendered via scratch DIB (readable on 1440p/4K) */
static void draw_status_pill(
    HDC mem_dc, HFONT font, uint32_t* px,
    const char* label, float pulse,
    uint8_t dot_r, uint8_t dot_g, uint8_t dot_b
) {
    wchar_t wlbl[32] = {0};
    MultiByteToWideChar(CP_UTF8, 0, label, -1, wlbl, 32);

    HGDIOBJ of = SelectObject(mem_dc, font);
    RECT mr = { 0, 0, 0, 0 };
    DrawTextW(mem_dc, wlbl, -1, &mr, DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX);
    SelectObject(mem_dc, of);

    int tw = (mr.right - mr.left) + 2;
    int pw = tw + 24;
    if (pw < 58) pw = 58;
    if (pw > IND_W - 4) pw = IND_W - 4;
    int ph = 20;
    int x0 = (IND_W - pw) / 2;
    int y0 = IND_H - ph - 2;

    draw_rounded_box(px, x0, y0, x0 + pw, y0 + ph, 9, 15, 20, 28, 214);
    /* Subtle hairline top sheen */
    for (int x = x0 + 8; x < x0 + pw - 8; x++) put_px(px, x, y0, 74, 92, 118, 170);

    uint8_t da = (uint8_t)(165 + 90.0f * pulse);
    draw_soft_disc(px, (float)(x0 + 10), (float)(y0 + ph / 2), 3.0f, dot_r, dot_g, dot_b, da);

    int b_w = pw - 20;
    int b_h = ph - 2;
    if (b_w <= 2 || b_h <= 2) return;

    BITMAPINFO bmi;
    memset(&bmi, 0, sizeof(bmi));
    bmi.bmiHeader.biSize = sizeof(BITMAPINFOHEADER);
    bmi.bmiHeader.biWidth = b_w;
    bmi.bmiHeader.biHeight = -b_h;
    bmi.bmiHeader.biPlanes = 1;
    bmi.bmiHeader.biBitCount = 32;
    bmi.bmiHeader.biCompression = BI_RGB;
    uint32_t* tpx = NULL;
    HBITMAP tbm = CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, (void**)&tpx, NULL, 0);
    if (!tbm || !tpx) return;
    memset(tpx, 0, (size_t)b_w * (size_t)b_h * 4);

    HDC tdc = CreateCompatibleDC(mem_dc);
    HGDIOBJ obm = SelectObject(tdc, tbm);
    HGDIOBJ of2 = SelectObject(tdc, font);
    SetBkMode(tdc, TRANSPARENT);
    SetTextColor(tdc, RGB(236, 242, 248));
    RECT tr = { 0, 0, b_w, b_h };
    DrawTextW(tdc, wlbl, -1, &tr, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
    SelectObject(tdc, of2);
    SelectObject(tdc, obm);
    DeleteDC(tdc);

    for (int y = 0; y < b_h; y++) {
        for (int x = 0; x < b_w; x++) {
            uint32_t sp = tpx[y * b_w + x];
            uint8_t sr = (uint8_t)((sp >> 16) & 0xFF);
            uint8_t sg = (uint8_t)((sp >> 8) & 0xFF);
            uint8_t sb = (uint8_t)(sp & 0xFF);
            uint8_t lum = (uint8_t)((sr + sg + sb) / 3);
            if (lum > 18) {
                put_px(px, x0 + 16 + x, y0 + 1 + y, 236, 242, 248, (uint8_t)((lum * 245) / 255));
            }
        }
    }
    DeleteObject(tbm);
}

/* ---------- Dynamic 32x32 System Tray HICON ---------- */
static HICON create_tray_icon(int style) {
    const int sz = 32;
    BITMAPINFO bmi;
    memset(&bmi, 0, sizeof(bmi));
    bmi.bmiHeader.biSize = sizeof(BITMAPINFOHEADER);
    bmi.bmiHeader.biWidth = sz;
    bmi.bmiHeader.biHeight = -sz;
    bmi.bmiHeader.biPlanes = 1;
    bmi.bmiHeader.biBitCount = 32;
    bmi.bmiHeader.biCompression = BI_RGB;

    uint32_t* px = NULL;
    HDC sdc = GetDC(NULL);
    HBITMAP color_bm = CreateDIBSection(sdc, &bmi, DIB_RGB_COLORS, (void**)&px, NULL, 0);
    HBITMAP mask_bm = CreateBitmap(sz, sz, 1, 1, NULL);
    ReleaseDC(NULL, sdc);
    if (!color_bm || !px || !mask_bm) {
        if (color_bm) DeleteObject(color_bm);
        if (mask_bm) DeleteObject(mask_bm);
        return LoadIconW(NULL, IDI_APPLICATION);
    }

    memset(px, 0, (size_t)sz * (size_t)sz * 4);
    draw_soft_disc_buf(px, sz, sz, 15.5f, 15.5f, 14.5f, 14, 20, 32, 240);
    if (style == 0) {
        /* Mambo navy beret + gold star + red ribbon */
        draw_ring_buf(px, sz, sz, 15.5f, 15.5f, 11.5f, 3.0f, 225, 45, 82, 255);
        draw_soft_disc_buf(px, sz, sz, 15.5f, 15.5f, 6.0f, 34, 64, 108, 255);
        draw_soft_disc_buf(px, sz, sz, 15.5f, 15.5f, 2.5f, 250, 204, 21, 255);
    } else if (style == 1) {
        /* Crab coral emblem */
        draw_ring_buf(px, sz, sz, 15.5f, 15.5f, 11.0f, 3.2f, 236, 108, 72, 255);
        draw_soft_disc_buf(px, sz, sz, 11.5f, 14.5f, 2.2f, 248, 250, 252, 255);
        draw_soft_disc_buf(px, sz, sz, 19.5f, 14.5f, 2.2f, 248, 250, 252, 255);
    } else if (style == 2) {
        /* Cortana cyan/blue dual rings */
        draw_ring_buf(px, sz, sz, 15.5f, 15.5f, 11.5f, 3.0f, 37, 130, 246, 255);
        draw_ring_buf(px, sz, sz, 15.5f, 15.5f, 6.5f, 2.6f, 56, 216, 248, 255);
    } else {
        /* Code green/cyan emblem */
        draw_ring_buf(px, sz, sz, 15.5f, 15.5f, 11.5f, 2.8f, 74, 222, 128, 255);
        draw_soft_disc_buf(px, sz, sz, 15.5f, 15.5f, 4.0f, 96, 196, 255, 255);
    }

    ICONINFO ii;
    memset(&ii, 0, sizeof(ii));
    ii.fIcon = TRUE;
    ii.hbmMask = mask_bm;
    ii.hbmColor = color_bm;
    HICON hicon = CreateIconIndirect(&ii);

    DeleteObject(color_bm);
    DeleteObject(mask_bm);
    return hicon ? hicon : LoadIconW(NULL, IDI_APPLICATION);
}

/* ---------- 4 Animated Styles ---------- */

static void render_mambo(HDC dc, HFONT font, uint32_t* px, int tick, const char* label) {
    float t = (float)tick * 0.14f;
    int bob = (int)roundf(sinf(t) * 2.2f);
    int ear_twitch = ((tick % 75) >= 66 && (tick % 75) <= 71) ? 1 : 0;
    int blink = ((tick % 90) >= 84 && (tick % 90) <= 87) ? 1 : 0;
    float pulse = 0.5f + 0.5f * sinf(t * 1.4f);

    draw_soft_disc(px, 58.0f, 84.0f, 20.0f, 0, 0, 0, 48);

    int ox = 26, oy = 12 + bob, s = 4;
    static const char* base[16] = {
        "....HH....HH....",
        "...HFFH..HFFH...",
        "...HFFBBBBBBH...",
        "..BBBBBBBBBBBB..",
        "..BBBYBBBBBBBB..",
        ".HRRRRRRRRRRRRH.",
        ".HHHHHHHHHHHHHH.",
        ".HHFFFFFFFFFFHH.",
        ".HHFEFFFFFFEFHH.",
        ".HHFKFFFFFFKFHH.",
        "..HHFFFFFFFFHH..",
        "...HHWWWRWWHH...",
        "..TTTTWRWRTTTT..",
        "..TTTTWWWWTTTT..",
        "...DD......DD...",
        "................",
    };

    for (int gy = 0; gy < 16; gy++) {
        for (int gx = 0; gx < 16; gx++) {
            char ch = base[gy][gx];
            if (ch == '.') continue;
            int dy = gy;
            if (ear_twitch && gy <= 2 && gx >= 10) dy = gy > 0 ? gy - 1 : gy;
            if (blink && ch == 'E') ch = 'D';
            uint8_t r=0, g=0, b=0;
            switch (ch) {
                case 'H': r=146; g=90;  b=58;  break;
                case 'D': r=92;  g=54;  b=36;  break;
                case 'B': r=34;  g=64;  b=108; break;
                case 'R': r=225; g=45;  b=82;  break;
                case 'Y': r=250; g=204; b=21;  break;
                case 'F': r=255; g=226; b=200; break;
                case 'K': r=251; g=152; b=168; break;
                case 'E': r=38;  g=24;  b=28;  break;
                case 'W': r=244; g=247; b=252; break;
                case 'T': r=56;  g=168; b=216; break;
                default: continue;
            }
            draw_block(px, ox, oy, gx, dy, s, r, g, b, 250);
        }
    }
    if ((tick / 12) % 2 == 0) {
        draw_soft_disc(px, 90.0f, 20.0f + bob, 2.5f, 250, 204, 21, 220);
    }
    draw_status_pill(dc, font, px, label && label[0] ? label : "Mambo", pulse, 52, 211, 153);
}

static void render_crab(HDC dc, HFONT font, uint32_t* px, int tick, const char* label) {
    float t = (float)tick * 0.16f;
    int sway = (int)roundf(sinf(t) * 3.0f);
    int snap = ((tick / 10) % 2 == 0) ? 1 : 0;
    int blink = ((tick % 85) >= 80) ? 1 : 0;
    float pulse = 0.5f + 0.5f * sinf(t * 1.3f);

    draw_soft_disc(px, 58.0f + sway, 82.0f, 22.0f, 0, 0, 0, 48);

    static const char* f0[14] = {
        ".OO..........OO.",
        "OOOO........OOOO",
        "O..O........O..O",
        ".OO..OOOOOO..OO.",
        "..OOOOOOOOOOOO..",
        ".OOOOOOOOOOOOOO.",
        ".OOOWKOOOOOWKOO.",
        ".OOOOOOOOOOOOOO.",
        "..OOOOOOOOOOOO..",
        "...OOOOOOOOOO...",
        "..O..O....O..O..",
        ".O...O....O...O.",
        "O....O....O....O",
        "................",
    };
    static const char* f1[14] = {
        "..OO........OO..",
        ".OOOO......OOOO.",
        "..OO........OO..",
        "..OO.OOOOOO.OO..",
        "..OOOOOOOOOOOO..",
        ".OOOOOOOOOOOOOO.",
        ".OOOWKOOOOOWKOO.",
        ".OOOOOOOOOOOOOO.",
        "..OOOOOOOOOOOO..",
        "...OOOOOOOOOO...",
        ".O...O....O...O.",
        "O....O....O....O",
        ".O...O....O...O.",
        "................",
    };
    const char** spr = snap ? f0 : f1;
    int ox = 26 + sway, oy = 20, s = 4;
    for (int gy = 0; gy < 14; gy++) {
        for (int gx = 0; gx < 16; gx++) {
            char ch = spr[gy][gx];
            if (ch == '.') continue;
            if (blink && (ch == 'W' || ch == 'K')) ch = 'O';
            uint8_t r=236, g=108, b=72;
            if (ch == 'W') { r=248; g=250; b=252; }
            else if (ch == 'K') { r=24; g=24; b=32; }
            else if (gy >= 9) { r=204; g=82; b=52; }
            draw_block(px, ox, oy, gx, gy, s, r, g, b, 250);
        }
    }
    draw_status_pill(dc, font, px, label && label[0] ? label : "Crab", pulse, 249, 115, 22);
}

static void render_orb(HDC dc, HFONT font, uint32_t* px, int tick, const char* label) {
    float t = (float)tick * 0.09f;
    float breathe = sinf(t);
    float breathe2 = sinf(t * 1.7f + 1.1f);
    float pulse = 0.5f + 0.5f * breathe;
    float cx = 58.0f, cy = 46.0f;

    draw_soft_disc(px, cx, cy, 31.0f, 12, 18, 30, 148);
    draw_ring(px, cx, cy, 22.0f + breathe * 3.2f, 5.5f, 37, 130, 246, 215);
    draw_ring(px, cx, cy, 13.0f - breathe2 * 2.2f, 4.2f, 56, 216, 248, 245);
    float ang = t * 1.4f;
    draw_soft_disc(px, cx + cosf(ang) * 23.0f, cy + sinf(ang) * 23.0f, 2.4f, 186, 230, 253, 240);
    draw_status_pill(dc, font, px, label && label[0] ? label : "Live", pulse, 56, 189, 248);
}

static void render_code(HDC dc, HFONT font, uint32_t* px, int tick, const char* label) {
    float t = (float)tick * 0.10f;
    float pulse = 0.5f + 0.5f * sinf(t);
    int cursor_on = ((tick / 14) % 2) == 0;

    draw_rounded_box(px, 24, 14, 92, 78, 14, 16, 21, 31, 216);
    for (int x = 34; x < 82; x++) put_px(px, x, 14, 88, 166, 255, 190);
    for (int x = 34; x < 82; x++) put_px(px, x, 77, 56, 72, 96, 170);

    static const char* glyph[9] = {
        "........../...",
        "..CC...../....",
        ".CC...../..CC.",
        "CC...../....CC",
        ".CC.../....CC.",
        "..CC./....CC..",
        "..../....CC...",
        ".../..........",
        "..............",
    };
    int ox = 30, oy = 27, s = 4;
    for (int gy = 0; gy < 9; gy++) {
        for (int gx = 0; gx < 14; gx++) {
            char ch = glyph[gy][gx];
            if (ch == 'C') draw_block(px, ox, oy, gx, gy, s, 96, 196, 255, 245);
            else if (ch == '/') draw_block(px, ox, oy, gx, gy, s, 74, 222, 128, 245);
        }
    }
    if (cursor_on) {
        draw_rounded_box(px, 48, 66, 68, 70, 1, 250, 204, 21, 235);
    }
    draw_status_pill(dc, font, px, label && label[0] ? label : "winctl", pulse, 74, 222, 128);
}

/* ---------- Window + System Tray Icon + Settings Popup Menu ---------- */

typedef struct ind_state {
    int                   style; /* 0=mambo, 1=crab, 2=orb, 3=code */
    int                   visible;
    int                   tray_enabled;
    int                   tick;
    int                   x, y;
    int                   dragging;
    int                   drag_moved;
    POINT                 drag_start;
    POINT                 drag_off;
    char                  label[32];
    HDC                   mem_dc;
    HBITMAP               bm;
    HGDIOBJ               old_bm;
    uint32_t*             px;
    HFONT                 font_pill;
    HICON                 tray_icon;
    NOTIFYICONDATAW       nid;
    int32_t               win_w;
    int32_t               win_h;
    int32_t               spin_mode;
    int32_t               form_mode;
    winctl_ind_render_cb  render_cb;
    void*                 render_ud;
    winctl_ind_action_cb  action_cb;
    void*                 action_ud;
} ind_state_t;

static const wchar_t* style_tip_name(int style) {
    switch (style % 4) {
        case 0: return L"winctl live (Mambo)";
        case 1: return L"winctl live (Crab)";
        case 2: return L"winctl live (Orb)";
        default: return L"winctl live (Code)";
    }
}

static void update_tray_icon(HWND hwnd, ind_state_t* st, DWORD msg) {
    if (!st || !st->tray_enabled) return;
    HICON old = st->tray_icon;
    st->tray_icon = create_tray_icon(st->style % 4);
    st->nid.cbSize = sizeof(NOTIFYICONDATAW);
    st->nid.hWnd = hwnd;
    st->nid.uID = TRAY_UID;
    st->nid.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
    st->nid.uCallbackMessage = WM_WINCTL_TRAY;
    st->nid.hIcon = st->tray_icon;
    wcsncpy_s(st->nid.szTip, 128,
              st->render_cb ? L"winctl live (3D Mambo)" : style_tip_name(st->style),
              _TRUNCATE);
    Shell_NotifyIconW(msg, &st->nid);
    if (old) DestroyIcon(old);
}

static void open_shell_target(const wchar_t* target) {
    ShellExecuteW(NULL, L"open", target, NULL, NULL, SW_SHOWNORMAL);
}

static void open_config_folder(int open_logs) {
    wchar_t base[MAX_PATH] = {0};
    if (GetEnvironmentVariableW(L"WINCTL_CONFIG_DIR", base, MAX_PATH) == 0) {
        wchar_t local[MAX_PATH] = {0};
        if (GetEnvironmentVariableW(L"LOCALAPPDATA", local, MAX_PATH) > 0) {
            swprintf(base, MAX_PATH, L"%s\\winctl", local);
        }
    }
    if (!base[0]) return;
    CreateDirectoryW(base, NULL);
    if (open_logs) {
        wchar_t logp[MAX_PATH] = {0};
        swprintf(logp, MAX_PATH, L"%s\\logs\\winctl.jsonl", base);
        if (GetFileAttributesW(logp) != INVALID_FILE_ATTRIBUTES) {
            open_shell_target(logp);
            return;
        }
        swprintf(logp, MAX_PATH, L"%s\\logs", base);
        CreateDirectoryW(logp, NULL);
        open_shell_target(logp);
    } else {
        open_shell_target(base);
    }
}

static void ind_redraw(HWND hwnd, ind_state_t* st) {
    if (!st || !st->px || !st->visible) return;
    int w = st->win_w > 0 ? st->win_w : IND_W;
    int h = st->win_h > 0 ? st->win_h : IND_H;
    memset(st->px, 0, (size_t)w * (size_t)h * 4);
    if (st->render_cb) {
        st->render_cb(st->px, w, h, st->tick, st->spin_mode, st->render_ud);
    } else {
        switch (st->style % 4) {
            case 0: render_mambo(st->mem_dc, st->font_pill, st->px, st->tick, st->label); break;
            case 1: render_crab(st->mem_dc, st->font_pill, st->px, st->tick, st->label); break;
            case 2: render_orb(st->mem_dc, st->font_pill, st->px, st->tick, st->label); break;
            default: render_code(st->mem_dc, st->font_pill, st->px, st->tick, st->label); break;
        }
    }

    HDC screen = GetDC(NULL);
    POINT dst = { st->x, st->y };
    POINT src = { 0, 0 };
    SIZE sz = { w, h };
    BLENDFUNCTION bf;
    bf.BlendOp = AC_SRC_OVER;
    bf.BlendFlags = 0;
    bf.SourceConstantAlpha = 255;
    bf.AlphaFormat = AC_SRC_ALPHA;
    UpdateLayeredWindow(hwnd, screen, &dst, &sz, st->mem_dc, &src, 0, &bf, ULW_ALPHA);
    ReleaseDC(NULL, screen);
}

static void show_settings_menu(HWND hwnd, ind_state_t* st) {
    HMENU menu = CreatePopupMenu();
    HMENU style_sub = CreatePopupMenu();
    HMENU handler_sub = CreatePopupMenu();
    HMENU set_sub = CreatePopupMenu();

    AppendMenuW(menu, MF_STRING, IDM_ACT_PROMPT, L"Anywhere Prompt\tAlt+Shift+Space");
    AppendMenuW(menu, MF_STRING, IDM_ACT_SKETCH, L"Anywhere Sketch\tAlt+Shift+S");
    AppendMenuW(menu, MF_STRING, IDM_ACT_SNIP,   L"Anywhere Snip\tAlt+Shift+X");
    AppendMenuW(menu, MF_STRING, IDM_ACT_PICK,   L"Eyedropper Pick\tAlt+Shift+C");
    AppendMenuW(menu, MF_STRING, IDM_ACT_STATUS_HUD, L"Show System Status HUD");
    AppendMenuW(menu, MF_SEPARATOR, 0, NULL);

    /* Dynamic Prompt Handler submenu (populated live from registry.json) */
    char hbuf[2048];
    char hnames[IDM_HND_MAX][64];
    int  hcount = 0;
    char hactive[64];
    strcpy_s(hactive, sizeof(hactive), "auto");
    hbuf[0] = '\0';
    if (g_query_handlers_cb) {
        g_query_handlers_cb(hbuf, (int32_t)sizeof(hbuf));
        char* p = hbuf;
        int line_idx = 0;
        while (*p) {
            char* nl = strchr(p, '\n');
            if (nl) *nl = '\0';
            if (line_idx == 0) {
                if (p[0]) strncpy_s(hactive, sizeof(hactive), p, _TRUNCATE);
            } else if (p[0] && hcount < IDM_HND_MAX) {
                strncpy_s(hnames[hcount], sizeof(hnames[hcount]), p, _TRUNCATE);
                hcount++;
            }
            line_idx++;
            if (!nl) break;
            p = nl + 1;
        }
    }
    int is_auto = (_stricmp(hactive, "auto") == 0);
    int is_none = (_stricmp(hactive, "none") == 0);
    AppendMenuW(handler_sub, MF_STRING | (is_auto ? MF_CHECKED : 0), IDM_HND_AUTO, L"Auto (Fallback Chain)");
    if (hcount > 0) {
        AppendMenuW(handler_sub, MF_SEPARATOR, 0, NULL);
        for (int i = 0; i < hcount; i++) {
            wchar_t wname[128] = {0};
            MultiByteToWideChar(CP_UTF8, 0, hnames[i], -1, wname, 127);
            int chk = (_stricmp(hactive, hnames[i]) == 0) ? MF_CHECKED : 0;
            AppendMenuW(handler_sub, MF_STRING | chk, (UINT_PTR)(IDM_HND_FIRST + i), wname);
        }
    } else {
        AppendMenuW(handler_sub, MF_STRING | MF_GRAYED, 0, L"(No handlers registered yet)");
    }
    AppendMenuW(handler_sub, MF_SEPARATOR, 0, NULL);
    AppendMenuW(handler_sub, MF_STRING | (is_none ? MF_CHECKED : 0), IDM_HND_NONE, L"None (Local Only)");
    AppendMenuW(menu, MF_POPUP, (UINT_PTR)handler_sub, L"Prompt Handler");

    if (st->render_cb) {
        HMENU form_sub = CreatePopupMenu();
        AppendMenuW(form_sub, MF_STRING | ((st->form_mode == 0) ? MF_CHECKED : 0), IDM_FORM_FULL,  L"Full Body 3D");
        AppendMenuW(form_sub, MF_STRING | ((st->form_mode == 1) ? MF_CHECKED : 0), IDM_FORM_CHIBI, L"Chibi 3D (SD)");
        AppendMenuW(form_sub, MF_STRING | ((st->form_mode == 2) ? MF_CHECKED : 0), IDM_FORM_BUST,  L"Close-Up Bust 3D");
        AppendMenuW(form_sub, MF_SEPARATOR, 0, NULL);
        AppendMenuW(form_sub, MF_STRING, IDM_MODEL_LOAD, L"Switch 3D Model File (.fbx / .glb / .vrm)...");
        AppendMenuW(menu, MF_POPUP, (UINT_PTR)form_sub, L"3D Model && Form");

        AppendMenuW(style_sub, MF_STRING | ((st->spin_mode % 3 == 0) ? MF_CHECKED : 0), IDM_SPIN_SWAY,  L"Idle Sway (Alive)");
        AppendMenuW(style_sub, MF_STRING | ((st->spin_mode % 3 == 1) ? MF_CHECKED : 0), IDM_SPIN_TURN,  L"360 Turntable Spin");
        AppendMenuW(style_sub, MF_STRING | ((st->spin_mode % 3 == 2) ? MF_CHECKED : 0), IDM_SPIN_FRONT, L"Steady Front Pose");
        AppendMenuW(menu, MF_POPUP, (UINT_PTR)style_sub, L"3D Motion Mode");
    } else {
        AppendMenuW(style_sub, MF_STRING | ((st->style % 4 == 0) ? MF_CHECKED : 0), IDM_STYLE_MAMBO, L"Mambo (Matikanetannhauser)");
        AppendMenuW(style_sub, MF_STRING | ((st->style % 4 == 1) ? MF_CHECKED : 0), IDM_STYLE_CRAB,  L"Crab");
        AppendMenuW(style_sub, MF_STRING | ((st->style % 4 == 2) ? MF_CHECKED : 0), IDM_STYLE_ORB,   L"Orb (Cortana)");
        AppendMenuW(style_sub, MF_STRING | ((st->style % 4 == 3) ? MF_CHECKED : 0), IDM_STYLE_CODE,  L"Code </>");
        AppendMenuW(menu, MF_POPUP, (UINT_PTR)style_sub, L"Indicator Style");
    }
    AppendMenuW(menu, MF_STRING | (st->visible ? MF_CHECKED : 0), IDM_TOGGLE_VISIBLE, L"Show Floating Indicator");

    AppendMenuW(set_sub, MF_STRING, IDM_SET_CONFIG_DIR, L"Open Config Folder (policy / registry / auth)");
    AppendMenuW(set_sub, MF_STRING, IDM_SET_LOGS,       L"Open Audit Logs (winctl.jsonl)");
    AppendMenuW(set_sub, MF_SEPARATOR, 0, NULL);
    AppendMenuW(set_sub, MF_STRING, IDM_SET_SOUND,      L"Windows Sound Settings");
    AppendMenuW(set_sub, MF_STRING, IDM_SET_DISPLAY,    L"Windows Display Settings");
    AppendMenuW(set_sub, MF_STRING, IDM_SET_WIFI,       L"Windows Wi-Fi Settings");
    AppendMenuW(set_sub, MF_STRING, IDM_SET_ETHERNET,   L"Windows Ethernet Settings");
    AppendMenuW(menu, MF_POPUP, (UINT_PTR)set_sub, L"Settings");

    AppendMenuW(menu, MF_SEPARATOR, 0, NULL);
    AppendMenuW(menu, MF_STRING, IDM_EXIT, L"Exit winctl");

    POINT pt;
    GetCursorPos(&pt);
    SetForegroundWindow(hwnd);
    UINT cmd = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NONOTIFY,
                              pt.x, pt.y, 0, hwnd, NULL);
    PostMessageW(hwnd, WM_NULL, 0, 0);
    DestroyMenu(menu);

    switch (cmd) {
        case IDM_ACT_PROMPT:     if (st->action_cb) st->action_cb(1, st->action_ud); break;
        case IDM_ACT_SKETCH:     if (st->action_cb) st->action_cb(2, st->action_ud); break;
        case IDM_ACT_SNIP:       if (st->action_cb) st->action_cb(3, st->action_ud); break;
        case IDM_ACT_PICK:       if (st->action_cb) st->action_cb(4, st->action_ud); break;
        case IDM_ACT_STATUS_HUD: if (st->action_cb) st->action_cb(5, st->action_ud); break;
        case IDM_STYLE_MAMBO:
        case IDM_STYLE_CRAB:
        case IDM_STYLE_ORB:
        case IDM_STYLE_CODE:
            st->style = (int)(cmd - IDM_STYLE_MAMBO);
            update_tray_icon(hwnd, st, NIM_MODIFY);
            ind_redraw(hwnd, st);
            break;
        case IDM_SPIN_SWAY:
        case IDM_SPIN_TURN:
        case IDM_SPIN_FRONT:
            st->spin_mode = (int)(cmd - IDM_SPIN_SWAY);
            ind_redraw(hwnd, st);
            break;
        case IDM_FORM_FULL:
        case IDM_FORM_CHIBI:
        case IDM_FORM_BUST:
            st->form_mode = (int)(cmd - IDM_FORM_FULL);
            if (g_model_cb) g_model_cb(st->form_mode, NULL, g_model_ud);
            ind_redraw(hwnd, st);
            break;
        case IDM_MODEL_LOAD: {
            wchar_t file_w[MAX_PATH] = {0};
            OPENFILENAMEW ofn;
            memset(&ofn, 0, sizeof(ofn));
            ofn.lStructSize = sizeof(ofn);
            ofn.hwndOwner = hwnd;
            ofn.lpstrFilter = L"3D Models (*.fbx;*.glb;*.gltf;*.vrm)\0*.fbx;*.glb;*.gltf;*.vrm\0All Files (*.*)\0*.*\0\0";
            ofn.lpstrFile = file_w;
            ofn.nMaxFile = MAX_PATH;
            ofn.Flags = OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR;
            if (GetOpenFileNameW(&ofn) && g_model_cb) {
                char utf8[MAX_PATH * 3];
                int n = WideCharToMultiByte(CP_UTF8, 0, file_w, -1, utf8, (int)sizeof(utf8), NULL, NULL);
                if (n > 0) {
                    g_model_cb(st->form_mode, utf8, g_model_ud);
                    ind_redraw(hwnd, st);
                }
            }
            break;
        }
        case IDM_TOGGLE_VISIBLE:
            st->visible = !st->visible;
            ShowWindow(hwnd, st->visible ? SW_SHOWNOACTIVATE : SW_HIDE);
            if (st->visible) ind_redraw(hwnd, st);
            break;
        case IDM_SET_CONFIG_DIR: open_config_folder(0); break;
        case IDM_SET_LOGS:       open_config_folder(1); break;
        case IDM_SET_SOUND:      open_shell_target(L"ms-settings:sound"); break;
        case IDM_SET_DISPLAY:    open_shell_target(L"ms-settings:display"); break;
        case IDM_SET_WIFI:       open_shell_target(L"ms-settings:network-wifi"); break;
        case IDM_SET_ETHERNET:   open_shell_target(L"ms-settings:network-ethernet"); break;
        case IDM_HND_AUTO:       if (g_select_handler_cb) g_select_handler_cb("auto"); break;
        case IDM_HND_NONE:       if (g_select_handler_cb) g_select_handler_cb("none"); break;
        case IDM_EXIT:           DestroyWindow(hwnd); break;
        default:
            if (cmd >= IDM_HND_FIRST && cmd < (UINT)(IDM_HND_FIRST + hcount)) {
                if (g_select_handler_cb) g_select_handler_cb(hnames[cmd - IDM_HND_FIRST]);
            }
            break;
    }
}

static LRESULT CALLBACK ind_wndproc(HWND hwnd, UINT msg, WPARAM wp, LPARAM lp) {
    ind_state_t* st = (ind_state_t*)GetWindowLongPtrW(hwnd, GWLP_USERDATA);
    switch (msg) {
        case WM_NCCREATE: {
            CREATESTRUCTW* cs = (CREATESTRUCTW*)lp;
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, (LONG_PTR)cs->lpCreateParams);
            return TRUE;
        }
        case WM_TIMER:
            if (wp == 1 && st) {
                st->tick++;
                ind_redraw(hwnd, st);
            } else if (wp == 2) {
                DestroyWindow(hwnd);
            } else if (wp == 3 && st) {
                KillTimer(hwnd, 3);
                if (st->action_cb) st->action_cb(1, st->action_ud);
            }
            return 0;
        case WM_LBUTTONDOWN:
            if (st) {
                SetCapture(hwnd);
                st->dragging = 1;
                st->drag_moved = 0;
                POINT pt;
                GetCursorPos(&pt);
                st->drag_start = pt;
                st->drag_off.x = pt.x - st->x;
                st->drag_off.y = pt.y - st->y;
            }
            return 0;
        case WM_MOUSEMOVE:
            if (st && st->dragging) {
                POINT pt;
                GetCursorPos(&pt);
                if (abs(pt.x - st->drag_start.x) > 5 || abs(pt.y - st->drag_start.y) > 5) {
                    st->drag_moved = 1;
                }
                if (st->drag_moved) {
                    st->x = pt.x - st->drag_off.x;
                    st->y = pt.y - st->drag_off.y;
                    ind_redraw(hwnd, st);
                }
            }
            return 0;
        case WM_LBUTTONUP:
            if (st && st->dragging) {
                int was_click = !st->drag_moved;
                st->dragging = 0;
                ReleaseCapture();
                if (was_click && st->action_cb) {
                    SetTimer(hwnd, 3, 220, NULL);
                }
            }
            return 0;
        case WM_LBUTTONDBLCLK:
            if (st) {
                KillTimer(hwnd, 3);
                if (st->render_cb) {
                    st->spin_mode = (st->spin_mode + 1) % 3; /* 0=sway, 1=360 spin, 2=front idle */
                } else {
                    st->style = (st->style + 1) % 4;
                    update_tray_icon(hwnd, st, NIM_MODIFY);
                }
                ind_redraw(hwnd, st);
            }
            return 0;
        case WM_RBUTTONUP:
            if (st) show_settings_menu(hwnd, st);
            return 0;
        case WM_WINCTL_TRAY:
            if (st) {
                UINT ev = (UINT)LOWORD(lp);
                if (ev == WM_RBUTTONUP || ev == WM_CONTEXTMENU) {
                    show_settings_menu(hwnd, st);
                } else if (ev == WM_LBUTTONUP) {
                    st->visible = !st->visible;
                    ShowWindow(hwnd, st->visible ? SW_SHOWNOACTIVATE : SW_HIDE);
                    if (st->visible) ind_redraw(hwnd, st);
                }
            }
            return 0;
        case WM_DESTROY:
            if (st && st->tray_enabled) {
                Shell_NotifyIconW(NIM_DELETE, &st->nid);
                if (st->tray_icon) {
                    DestroyIcon(st->tray_icon);
                    st->tray_icon = NULL;
                }
            }
            PostQuitMessage(0);
            return 0;
        default:
            return DefWindowProcW(hwnd, msg, wp, lp);
    }
}

int32_t winctl_indicator_run_ex(
    int32_t style,
    const char* label_utf8,
    int32_t pos_x,
    int32_t pos_y,
    uint32_t duration_ms,
    int32_t with_tray,
    winctl_ind_action_cb action_cb,
    void* action_ud
) {
    HDC screen = GetDC(NULL);
    BITMAPINFO bmi;
    memset(&bmi, 0, sizeof(bmi));
    bmi.bmiHeader.biSize = sizeof(BITMAPINFOHEADER);
    bmi.bmiHeader.biWidth = IND_W;
    bmi.bmiHeader.biHeight = -IND_H;
    bmi.bmiHeader.biPlanes = 1;
    bmi.bmiHeader.biBitCount = 32;
    bmi.bmiHeader.biCompression = BI_RGB;

    void* bits = NULL;
    HBITMAP bm = CreateDIBSection(screen, &bmi, DIB_RGB_COLORS, &bits, NULL, 0);
    HDC mem_dc = CreateCompatibleDC(screen);
    ReleaseDC(NULL, screen);
    if (!bm || !bits || !mem_dc) {
        if (bm) DeleteObject(bm);
        if (mem_dc) DeleteDC(mem_dc);
        return 0;
    }

    RECT work;
    SystemParametersInfoW(SPI_GETWORKAREA, 0, &work, 0);

    ind_state_t st;
    memset(&st, 0, sizeof(st));
    st.style = (style < 0) ? 0 : (style % 4);
    st.visible = 1;
    st.tray_enabled = with_tray ? 1 : 0;
    st.x = (pos_x >= 0) ? pos_x : (work.right - IND_W - 18);
    st.y = (pos_y >= 0) ? pos_y : (work.bottom - IND_H - 18);
    if (label_utf8 && label_utf8[0]) {
        snprintf(st.label, sizeof(st.label), "%s", label_utf8);
    }
    st.mem_dc = mem_dc;
    st.bm = bm;
    st.old_bm = SelectObject(mem_dc, bm);
    st.px = (uint32_t*)bits;
    st.font_pill = CreateFontW(-12, 0, 0, 0, FW_SEMIBOLD, FALSE, FALSE, FALSE,
                               DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS,
                               CLEARTYPE_QUALITY, DEFAULT_PITCH, L"Segoe UI");
    st.action_cb = action_cb;
    st.action_ud = action_ud;

    HINSTANCE hinst = GetModuleHandleW(NULL);
    const wchar_t* cls = L"WinCtlIndicatorLayeredClass";
    WNDCLASSW wc;
    memset(&wc, 0, sizeof(wc));
    wc.style = CS_DBLCLKS;
    wc.lpfnWndProc = ind_wndproc;
    wc.hInstance = hinst;
    wc.hCursor = LoadCursorW(NULL, IDC_HAND);
    wc.lpszClassName = cls;
    RegisterClassW(&wc);

    HWND hwnd = CreateWindowExW(
        WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED,
        cls, L"winctl indicator",
        WS_POPUP,
        st.x, st.y, IND_W, IND_H,
        NULL, NULL, hinst, &st
    );
    if (hwnd) {
        update_tray_icon(hwnd, &st, NIM_ADD);
        ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        ind_redraw(hwnd, &st);
        SetTimer(hwnd, 1, 33, NULL);
        if (duration_ms > 0) {
            SetTimer(hwnd, 2, duration_ms, NULL);
        }
        MSG msg;
        while (GetMessageW(&msg, NULL, 0, 0) > 0) {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    SelectObject(mem_dc, st.old_bm);
    DeleteObject(bm);
    DeleteDC(mem_dc);
    DeleteObject(st.font_pill);
    return 1;
}

int32_t winctl_custom_indicator_run(
    int32_t width,
    int32_t height,
    const char* label_utf8,
    int32_t pos_x,
    int32_t pos_y,
    uint32_t duration_ms,
    int32_t with_tray,
    int32_t initial_form,
    winctl_ind_render_cb render_cb,
    void* render_ud,
    winctl_ind_action_cb action_cb,
    void* action_ud
) {
    int w = (width >= 64 && width <= 640) ? width : 240;
    int h = (height >= 64 && height <= 640) ? height : 300;
    HDC screen = GetDC(NULL);
    BITMAPINFO bmi;
    memset(&bmi, 0, sizeof(bmi));
    bmi.bmiHeader.biSize = sizeof(BITMAPINFOHEADER);
    bmi.bmiHeader.biWidth = w;
    bmi.bmiHeader.biHeight = -h;
    bmi.bmiHeader.biPlanes = 1;
    bmi.bmiHeader.biBitCount = 32;
    bmi.bmiHeader.biCompression = BI_RGB;

    void* bits = NULL;
    HBITMAP bm = CreateDIBSection(screen, &bmi, DIB_RGB_COLORS, &bits, NULL, 0);
    HDC mem_dc = CreateCompatibleDC(screen);
    ReleaseDC(NULL, screen);
    if (!bm || !bits || !mem_dc) {
        if (bm) DeleteObject(bm);
        if (mem_dc) DeleteDC(mem_dc);
        return 0;
    }

    RECT work;
    SystemParametersInfoW(SPI_GETWORKAREA, 0, &work, 0);

    ind_state_t st;
    memset(&st, 0, sizeof(st));
    st.style = 0;
    st.visible = 1;
    st.tray_enabled = with_tray ? 1 : 0;
    st.win_w = w;
    st.win_h = h;
    st.form_mode = initial_form;
    st.x = (pos_x >= 0) ? pos_x : (work.right - w - 20);
    st.y = (pos_y >= 0) ? pos_y : (work.bottom - h - 16);
    if (label_utf8 && label_utf8[0]) {
        snprintf(st.label, sizeof(st.label), "%s", label_utf8);
    }
    st.mem_dc = mem_dc;
    st.bm = bm;
    st.old_bm = SelectObject(mem_dc, bm);
    st.px = (uint32_t*)bits;
    st.font_pill = CreateFontW(-12, 0, 0, 0, FW_SEMIBOLD, FALSE, FALSE, FALSE,
                               DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS,
                               CLEARTYPE_QUALITY, DEFAULT_PITCH, L"Segoe UI");
    st.render_cb = render_cb;
    st.render_ud = render_ud;
    st.action_cb = action_cb;
    st.action_ud = action_ud;

    HINSTANCE hinst = GetModuleHandleW(NULL);
    const wchar_t* cls = L"WinCtlIndicatorLayeredClass";
    WNDCLASSW wc;
    memset(&wc, 0, sizeof(wc));
    wc.style = CS_DBLCLKS;
    wc.lpfnWndProc = ind_wndproc;
    wc.hInstance = hinst;
    wc.hCursor = LoadCursorW(NULL, IDC_HAND);
    wc.lpszClassName = cls;
    RegisterClassW(&wc);

    HWND hwnd = CreateWindowExW(
        WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED,
        cls, L"winctl 3d indicator",
        WS_POPUP,
        st.x, st.y, w, h,
        NULL, NULL, hinst, &st
    );
    if (hwnd) {
        update_tray_icon(hwnd, &st, NIM_ADD);
        ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        ind_redraw(hwnd, &st);
        SetTimer(hwnd, 1, 33, NULL);
        if (duration_ms > 0) SetTimer(hwnd, 2, duration_ms, NULL);
        MSG msg;
        while (GetMessageW(&msg, NULL, 0, 0) > 0) {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    SelectObject(mem_dc, st.old_bm);
    DeleteObject(bm);
    DeleteDC(mem_dc);
    DeleteObject(st.font_pill);
    return 1;
}

int32_t winctl_indicator_run(
    int32_t style,
    const char* label_utf8,
    int32_t pos_x,
    int32_t pos_y,
    uint32_t duration_ms
) {
    return winctl_indicator_run_ex(style, label_utf8, pos_x, pos_y, duration_ms, 1, NULL, NULL);
}
