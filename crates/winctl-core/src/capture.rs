use std::ffi::c_void;
use std::fs::File;
use std::io::BufWriter;
use std::path::Path;
use std::time::Instant;

use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CAPTUREBLT, CreateCompatibleBitmap,
    CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, GetDIBits, ReleaseDC,
    SRCCOPY, SelectObject,
};
use windows::Win32::Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow};
use windows::Win32::UI::WindowsAndMessaging::{GetDesktopWindow, IsIconic};

use crate::error::{ErrorCode, Result, WinCtlError};
use crate::protocol::{ElementInfo, Rect, ShotResult, WindowInfo};
use crate::win32::{hwnd_from_u64, virtual_screen_rect};

const PW_RENDERFULLCONTENT: u32 = 0x00000002;

pub struct RgbaImage {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

pub fn capture_window_rgba(win: &WindowInfo) -> Result<(RgbaImage, (i32, i32))> {
    let hwnd = hwnd_from_u64(win.hwnd);
    unsafe {
        if IsIconic(hwnd).as_bool() {
            return Err(WinCtlError::new(
                ErrorCode::Minimized,
                format!("window 0x{:X} '{}' is minimized", win.hwnd, win.title),
            ));
        }
    }
    let w = win.rect.w.max(0) as u32;
    let h = win.rect.h.max(0) as u32;
    if w == 0 || h == 0 {
        return Err(WinCtlError::new(
            ErrorCode::BlankCapture,
            "window has zero width or height",
        ));
    }

    let img = unsafe {
        let hdc_screen = GetDC(None);
        let hdc_mem = CreateCompatibleDC(hdc_screen);
        let hbm = CreateCompatibleBitmap(hdc_screen, w as i32, h as i32);
        let old = SelectObject(hdc_mem, hbm);

        let ok = PrintWindow(hwnd, hdc_mem, PRINT_WINDOW_FLAGS(PW_RENDERFULLCONTENT)).as_bool();
        let rgba = if ok {
            read_dib_rgba(hdc_mem, hbm, w, h)
        } else {
            Err(WinCtlError::win32("PrintWindow returned false"))
        };

        SelectObject(hdc_mem, old);
        let _ = DeleteObject(hbm);
        let _ = DeleteDC(hdc_mem);
        ReleaseDC(None, hdc_screen);
        rgba?
    };

    if is_near_uniform(&img) {
        return Err(WinCtlError::new(
            ErrorCode::BlankCapture,
            "captured window surface is uniform/blank",
        ));
    }

    Ok((img, (win.rect.x, win.rect.y)))
}

pub fn capture_screen_rgba() -> Result<(RgbaImage, (i32, i32))> {
    let vr = virtual_screen_rect();
    let w = vr.w.max(1) as u32;
    let h = vr.h.max(1) as u32;

    let img = unsafe {
        let desktop = GetDesktopWindow();
        let hdc_screen = GetDC(desktop);
        let hdc_mem = CreateCompatibleDC(hdc_screen);
        let hbm = CreateCompatibleBitmap(hdc_screen, w as i32, h as i32);
        let old = SelectObject(hdc_mem, hbm);

        let blit_ok = BitBlt(
            hdc_mem,
            0,
            0,
            w as i32,
            h as i32,
            hdc_screen,
            vr.x,
            vr.y,
            SRCCOPY | CAPTUREBLT,
        )
        .is_ok();

        let rgba = if blit_ok {
            read_dib_rgba(hdc_mem, hbm, w, h)
        } else {
            Err(WinCtlError::win32("BitBlt failed"))
        };

        SelectObject(hdc_mem, old);
        let _ = DeleteObject(hbm);
        let _ = DeleteDC(hdc_mem);
        ReleaseDC(desktop, hdc_screen);
        rgba?
    };

    Ok((img, (vr.x, vr.y)))
}

unsafe fn read_dib_rgba(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    hbm: windows::Win32::Graphics::Gdi::HBITMAP,
    w: u32,
    h: u32,
) -> Result<RgbaImage> {
    let mut bmi = BITMAPINFO::default();
    bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
    bmi.bmiHeader.biWidth = w as i32;
    bmi.bmiHeader.biHeight = -(h as i32); // top-down
    bmi.bmiHeader.biPlanes = 1;
    bmi.bmiHeader.biBitCount = 32;
    bmi.bmiHeader.biCompression = BI_RGB.0;

    let mut buf = vec![0u8; (w as usize) * (h as usize) * 4];
    let lines = GetDIBits(
        hdc,
        hbm,
        0,
        h,
        Some(buf.as_mut_ptr() as *mut c_void),
        &mut bmi,
        DIB_RGB_COLORS,
    );
    if lines == 0 {
        return Err(WinCtlError::win32("GetDIBits returned 0 scanlines"));
    }

    // BGRA -> RGBA with opaque alpha
    for px in buf.chunks_exact_mut(4) {
        px.swap(0, 2);
        px[3] = 255;
    }

    Ok(RgbaImage {
        width: w,
        height: h,
        data: buf,
    })
}

pub fn is_near_uniform(img: &RgbaImage) -> bool {
    if img.data.len() < 16 {
        return true;
    }
    let step = ((img.width as usize * img.height as usize) / 256).max(1);
    let r0 = img.data[0];
    let g0 = img.data[1];
    let b0 = img.data[2];
    let mut diffs = 0usize;
    let mut i = 0usize;
    while i * 4 + 3 < img.data.len() {
        let base = i * 4;
        if img.data[base].abs_diff(r0) > 4
            || img.data[base + 1].abs_diff(g0) > 4
            || img.data[base + 2].abs_diff(b0) > 4
        {
            diffs += 1;
            if diffs >= 4 {
                return false;
            }
        }
        i += step;
    }
    true
}

/// 64x36 luminance fingerprint for fast zero-token visual delta detection.
pub fn luminance_fingerprint(img: &RgbaImage) -> [u8; 64 * 36] {
    let mut fp = [0u8; 64 * 36];
    for fy in 0..36usize {
        let sy = (fy * img.height as usize) / 36;
        for fx in 0..64usize {
            let sx = (fx * img.width as usize) / 64;
            let idx = (sy * img.width as usize + sx) * 4;
            if idx + 2 < img.data.len() {
                let r = img.data[idx] as u32;
                let g = img.data[idx + 1] as u32;
                let b = img.data[idx + 2] as u32;
                fp[fy * 64 + fx] = ((r * 77 + g * 150 + b * 29) >> 8) as u8;
            }
        }
    }
    fp
}

pub fn fingerprint_delta_pct(a: &[u8; 64 * 36], b: &[u8; 64 * 36]) -> f64 {
    let changed = a
        .iter()
        .zip(b.iter())
        .filter(|(&x, &y)| x.abs_diff(y) > 10)
        .count();
    (changed as f64) * 100.0 / (a.len() as f64)
}

pub fn downscale_if_needed(img: RgbaImage, max_dim: u32) -> (RgbaImage, f64) {
    let longest = img.width.max(img.height);
    if max_dim == 0 || longest <= max_dim {
        return (img, 1.0);
    }
    let scale = max_dim as f64 / longest as f64;
    let nw = ((img.width as f64 * scale).round() as u32).max(1);
    let nh = ((img.height as f64 * scale).round() as u32).max(1);
    let mut out = vec![0u8; (nw as usize) * (nh as usize) * 4];

    for y in 0..nh {
        let sy = ((y as f64) / scale).floor() as u32;
        let sy = sy.min(img.height - 1);
        for x in 0..nw {
            let sx = ((x as f64) / scale).floor() as u32;
            let sx = sx.min(img.width - 1);
            let src = ((sy * img.width + sx) * 4) as usize;
            let dst = ((y * nw + x) * 4) as usize;
            out[dst..dst + 4].copy_from_slice(&img.data[src..src + 4]);
        }
    }
    (
        RgbaImage {
            width: nw,
            height: nh,
            data: out,
        },
        scale,
    )
}

pub fn draw_som_overlay(
    img: &mut RgbaImage,
    origin: (i32, i32),
    scale: f64,
    elements: &[ElementInfo],
) -> usize {
    let mut drawn = 0usize;
    for elem in elements {
        if elem.offscreen || elem.rect.is_empty() {
            continue;
        }
        let rx = ((elem.rect.x - origin.0) as f64 * scale).round() as i32;
        let ry = ((elem.rect.y - origin.1) as f64 * scale).round() as i32;
        let rw = (elem.rect.w as f64 * scale).round() as i32;
        let rh = (elem.rect.h as f64 * scale).round() as i32;
        if rw < 4 || rh < 4 || rx >= img.width as i32 || ry >= img.height as i32 || rx + rw <= 0 || ry + rh <= 0 {
            continue;
        }

        let box_rect = Rect {
            x: rx.clamp(0, img.width as i32 - 1),
            y: ry.clamp(0, img.height as i32 - 1),
            w: rw.min(img.width as i32 - rx.max(0)),
            h: rh.min(img.height as i32 - ry.max(0)),
        };

        draw_rect_outline(img, box_rect, [230, 57, 70, 255], 2);

        let label = &elem.id;
        let badge_w = (label.len() as i32) * 6 + 6;
        let badge_h = 11;
        let bx = box_rect.x.clamp(0, (img.width as i32 - badge_w).max(0));
        let by = (box_rect.y - badge_h).max(0);
        fill_rect(
            img,
            Rect {
                x: bx,
                y: by,
                w: badge_w,
                h: badge_h,
            },
            [20, 20, 20, 255],
        );
        draw_text_5x7(img, bx + 3, by + 2, label, [255, 240, 80, 255]);
        drawn += 1;
    }
    drawn
}

pub fn save_png(img: &RgbaImage, path: &Path) -> Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    let file = File::create(path)?;
    let w = BufWriter::new(file);
    let mut encoder = png::Encoder::new(w, img.width, img.height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder
        .write_header()
        .map_err(|e| WinCtlError::win32(format!("PNG header error: {e}")))?;
    writer
        .write_image_data(&img.data)
        .map_err(|e| WinCtlError::win32(format!("PNG write error: {e}")))?;
    Ok(())
}

pub fn capture_and_save(
    win: Option<&WindowInfo>,
    out_path: &str,
    max_dim: u32,
    som_elements: Option<(&[ElementInfo], &str)>,
) -> Result<ShotResult> {
    let start = Instant::now();
    let (raw, origin) = match win {
        Some(w) => capture_window_rgba(w)?,
        None => capture_screen_rgba()?,
    };
    let orig_width = raw.width;
    let orig_height = raw.height;
    let (mut img, scale) = downscale_if_needed(raw, max_dim);
    let (som_count, snapshot_id) = match som_elements {
        Some((elems, sid)) => (
            draw_som_overlay(&mut img, origin, scale, elems),
            Some(sid.to_string()),
        ),
        None => (0, None),
    };
    save_png(&img, Path::new(out_path))?;
    Ok(ShotResult {
        path: out_path.to_string(),
        width: img.width,
        height: img.height,
        orig_width,
        orig_height,
        scale,
        origin,
        som_count,
        elapsed_ms: start.elapsed().as_millis() as u64,
        hwnd: win.map(|w| w.hwnd),
        snapshot_id,
    })
}

fn set_px(img: &mut RgbaImage, x: i32, y: i32, rgba: [u8; 4]) {
    if x < 0 || y < 0 || x >= img.width as i32 || y >= img.height as i32 {
        return;
    }
    let idx = ((y as u32 * img.width + x as u32) * 4) as usize;
    img.data[idx..idx + 4].copy_from_slice(&rgba);
}

fn fill_rect(img: &mut RgbaImage, r: Rect, rgba: [u8; 4]) {
    for y in r.y..(r.y + r.h) {
        for x in r.x..(r.x + r.w) {
            set_px(img, x, y, rgba);
        }
    }
}

fn draw_rect_outline(img: &mut RgbaImage, r: Rect, rgba: [u8; 4], thickness: i32) {
    for t in 0..thickness {
        for x in r.x..(r.x + r.w) {
            set_px(img, x, r.y + t, rgba);
            set_px(img, x, r.y + r.h - 1 - t, rgba);
        }
        for y in r.y..(r.y + r.h) {
            set_px(img, r.x + t, y, rgba);
            set_px(img, r.x + r.w - 1 - t, y, rgba);
        }
    }
}

fn glyph_5x7(ch: char) -> [u8; 7] {
    match ch {
        '0' => [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E],
        '1' => [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E],
        '2' => [0x0E, 0x11, 0x01, 0x06, 0x08, 0x10, 0x1F],
        '3' => [0x1E, 0x01, 0x01, 0x0E, 0x01, 0x01, 0x1E],
        '4' => [0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02],
        '5' => [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E],
        '6' => [0x06, 0x08, 0x10, 0x1E, 0x11, 0x11, 0x0E],
        '7' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        '8' => [0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E],
        '9' => [0x0E, 0x11, 0x11, 0x0F, 0x01, 0x02, 0x0C],
        'e' | 'E' => [0x00, 0x00, 0x0E, 0x11, 0x1F, 0x10, 0x0E],
        'c' | 'C' => [0x00, 0x00, 0x0E, 0x10, 0x10, 0x10, 0x0E],
        _ => [0x0E, 0x01, 0x06, 0x04, 0x04, 0x00, 0x04],
    }
}

fn draw_text_5x7(img: &mut RgbaImage, x: i32, y: i32, text: &str, rgba: [u8; 4]) {
    let mut cx = x;
    for ch in text.chars() {
        let rows = glyph_5x7(ch);
        for (ry, row) in rows.iter().enumerate() {
            for rx in 0..5 {
                if (row & (1 << (4 - rx))) != 0 {
                    set_px(img, cx + rx, y + ry as i32, rgba);
                }
            }
        }
        cx += 6;
    }
}
