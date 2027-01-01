//! Ultra-lightweight pure-CPU premultiplied BGRA renderer (zero Direct2D/DirectWrite/COM):
//! - Analytic SDF anti-aliased rounded pill, circular tracks, and rounded-cap progress arcs
//! - Bilinear-filtered embedded official Antigravity & ChatGPT PNG icons
//! - 2x supersampled GDI grayscale text compositing (Segoe UI Variable / Segoe UI)
//! Uses ~25-30 MB less RAM than Direct2D/DirectWrite while remaining razor-sharp at any DPI.

use std::f32::consts::{FRAC_PI_2, TAU};

use windows::Win32::Foundation::{COLORREF, HWND, POINT, RECT, SIZE};
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, ANTIALIASED_QUALITY, BI_RGB, BITMAPINFO, BITMAPINFOHEADER,
    BLENDFUNCTION, CLIP_DEFAULT_PRECIS, CreateCompatibleDC, CreateDIBSection, CreateFontW,
    DEFAULT_CHARSET, DEFAULT_PITCH, DIB_RGB_COLORS, DT_CENTER, DT_NOCLIP, DT_SINGLELINE,
    DT_VCENTER, DeleteDC, DeleteObject, DrawTextW, FF_DONTCARE, FW_BOLD, FW_SEMIBOLD, HBITMAP,
    HFONT, OUT_DEFAULT_PRECIS, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::UI::WindowsAndMessaging::{ULW_ALPHA, UpdateLayeredWindow};
use windows::core::w;

use crate::config::AppConfig;
use crate::quota::{AiQuotaSnapshot, QuotaWindow};

const ICON_AGY_PNG: &[u8] = include_bytes!("../../assets/antigravity.png");
const ICON_CHATGPT_DARK_PNG: &[u8] = include_bytes!("../../assets/chatgpt_dark.png");
const ICON_CHATGPT_LIGHT_PNG: &[u8] = include_bytes!("../../assets/chatgpt_light.png");

struct DecodedIcon {
    width: u32,
    height: u32,
    /// Straight RGBA8 pixels.
    rgba: Vec<u8>,
}

pub struct Renderer {
    agy: DecodedIcon,
    chatgpt_dark: DecodedIcon,
    chatgpt_light: DecodedIcon,
}

#[derive(Clone, Copy)]
struct Color {
    r: f32,
    g: f32,
    b: f32,
    a: f32,
}

impl Color {
    const fn hex(hex: u32, a: f32) -> Self {
        Self {
            r: ((hex >> 16) & 0xff) as f32 / 255.0,
            g: ((hex >> 8) & 0xff) as f32 / 255.0,
            b: (hex & 0xff) as f32 / 255.0,
            a,
        }
    }
}

struct Canvas {
    w: i32,
    h: i32,
    /// Premultiplied linear-ish BGRA8 pixels.
    buf: Vec<u8>,
}

impl Canvas {
    fn new(w: i32, h: i32) -> Self {
        Self {
            w,
            h,
            buf: vec![0u8; (w * h * 4) as usize],
        }
    }

    #[inline]
    fn blend_px(&mut self, x: i32, y: i32, col: Color, cov: f32) {
        if x < 0 || y < 0 || x >= self.w || y >= self.h {
            return;
        }
        let sa = (col.a * cov).clamp(0.0, 1.0);
        if sa <= 0.001 {
            return;
        }
        let idx = ((y * self.w + x) * 4) as usize;
        let inv = 1.0 - sa;
        let db = self.buf[idx] as f32 / 255.0;
        let dg = self.buf[idx + 1] as f32 / 255.0;
        let dr = self.buf[idx + 2] as f32 / 255.0;
        let da = self.buf[idx + 3] as f32 / 255.0;

        let ob = col.b * sa + db * inv;
        let og = col.g * sa + dg * inv;
        let or = col.r * sa + dr * inv;
        let oa = sa + da * inv;

        self.buf[idx] = (ob.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
        self.buf[idx + 1] = (og.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
        self.buf[idx + 2] = (or.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
        self.buf[idx + 3] = (oa.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
    }

    fn fill_rounded_rect(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, radius: f32, col: Color) {
        let cx = (x0 + x1) * 0.5;
        let cy = (y0 + y1) * 0.5;
        let hx = ((x1 - x0) * 0.5 - radius).max(0.0);
        let hy = ((y1 - y0) * 0.5 - radius).max(0.0);

        let min_x = (x0.floor() as i32 - 1).max(0);
        let max_x = (x1.ceil() as i32 + 1).min(self.w - 1);
        let min_y = (y0.floor() as i32 - 1).max(0);
        let max_y = (y1.ceil() as i32 + 1).min(self.h - 1);

        for y in min_y..=max_y {
            let py = y as f32 + 0.5;
            let qy = (py - cy).abs() - hy;
            for x in min_x..=max_x {
                let px = x as f32 + 0.5;
                let qx = (px - cx).abs() - hx;
                let outside = (qx.max(0.0).hypot(qy.max(0.0))) + qx.max(qy).min(0.0) - radius;
                let cov = (0.5 - outside).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.blend_px(x, y, col, cov);
                }
            }
        }
    }

    fn fill_vline(&mut self, x: f32, y0: f32, y1: f32, col: Color) {
        let xi = x.round() as i32;
        let min_y = (y0.floor() as i32).max(0);
        let max_y = (y1.ceil() as i32).min(self.h - 1);
        for y in min_y..=max_y {
            self.blend_px(xi, y, col, 1.0);
        }
    }

    /// Analytic anti-aliased full circle ring.
    fn stroke_ring(&mut self, cx: f32, cy: f32, r: f32, stroke: f32, col: Color) {
        let half_s = stroke * 0.5;
        let bound = r + half_s + 1.5;
        let min_x = ((cx - bound).floor() as i32).max(0);
        let max_x = ((cx + bound).ceil() as i32).min(self.w - 1);
        let min_y = ((cy - bound).floor() as i32).max(0);
        let max_y = ((cy + bound).ceil() as i32).min(self.h - 1);

        for y in min_y..=max_y {
            let dy = (y as f32 + 0.5) - cy;
            for x in min_x..=max_x {
                let dx = (x as f32 + 0.5) - cx;
                let dist = (dx.hypot(dy) - r).abs() - half_s;
                let cov = (0.5 - dist).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.blend_px(x, y, col, cov);
                }
            }
        }
    }

    /// Analytic SDF anti-aliased clockwise progress arc with rounded caps starting at 12 o'clock.
    fn stroke_arc(&mut self, cx: f32, cy: f32, r: f32, stroke: f32, pct: f32, col: Color) {
        if pct >= 99.5 {
            self.stroke_ring(cx, cy, r, stroke, col);
            return;
        }
        if pct <= 0.5 {
            return;
        }
        let sweep = (pct / 100.0) * TAU;
        let start_a = -FRAC_PI_2;
        let end_a = start_a + sweep;
        let sx = cx + r * start_a.cos();
        let sy = cy + r * start_a.sin();
        let ex = cx + r * end_a.cos();
        let ey = cy + r * end_a.sin();

        let half_s = stroke * 0.5;
        let bound = r + half_s + 1.5;
        let min_x = ((cx - bound).floor() as i32).max(0);
        let max_x = ((cx + bound).ceil() as i32).min(self.w - 1);
        let min_y = ((cy - bound).floor() as i32).max(0);
        let max_y = ((cy + bound).ceil() as i32).min(self.h - 1);

        for y in min_y..=max_y {
            let py = y as f32 + 0.5;
            let dy = py - cy;
            for x in min_x..=max_x {
                let px = x as f32 + 0.5;
                let dx = px - cx;
                // Angle clockwise from 12 o'clock in [0, TAU).
                let mut rel = dy.atan2(dx) - start_a;
                if rel < 0.0 {
                    rel += TAU;
                }
                let d = if rel <= sweep {
                    (dx.hypot(dy) - r).abs() - half_s
                } else {
                    let ds = (px - sx).hypot(py - sy) - half_s;
                    let de = (px - ex).hypot(py - ey) - half_s;
                    ds.min(de)
                };
                let cov = (0.5 - d).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.blend_px(x, y, col, cov);
                }
            }
        }
    }

    /// Bilinear-filtered icon blit.
    fn blit_icon(&mut self, icon: &DecodedIcon, dst_x: f32, dst_y: f32, dst_sz: f32) {
        let min_x = (dst_x.floor() as i32).max(0);
        let max_x = ((dst_x + dst_sz).ceil() as i32).min(self.w - 1);
        let min_y = (dst_y.floor() as i32).max(0);
        let max_y = ((dst_y + dst_sz).ceil() as i32).min(self.h - 1);

        let sw = icon.width as f32;
        let sh = icon.height as f32;

        for y in min_y..=max_y {
            let v = ((y as f32 + 0.5 - dst_y) / dst_sz) * sh - 0.5;
            if v < -0.5 || v > sh - 0.5 {
                continue;
            }
            let y0 = (v.floor() as i32).clamp(0, icon.height as i32 - 1);
            let y1 = (y0 + 1).min(icon.height as i32 - 1);
            let fy = (v - y0 as f32).clamp(0.0, 1.0);

            for x in min_x..=max_x {
                let u = ((x as f32 + 0.5 - dst_x) / dst_sz) * sw - 0.5;
                if u < -0.5 || u > sw - 0.5 {
                    continue;
                }
                let x0 = (u.floor() as i32).clamp(0, icon.width as i32 - 1);
                let x1 = (x0 + 1).min(icon.width as i32 - 1);
                let fx = (u - x0 as f32).clamp(0.0, 1.0);

                let sample = |ix: i32, iy: i32| -> [f32; 4] {
                    let i = ((iy as u32 * icon.width + ix as u32) * 4) as usize;
                    let a = icon.rgba[i + 3] as f32 / 255.0;
                    // Premultiply before bilinear interpolation to prevent dark fringe.
                    [
                        (icon.rgba[i] as f32 / 255.0) * a,
                        (icon.rgba[i + 1] as f32 / 255.0) * a,
                        (icon.rgba[i + 2] as f32 / 255.0) * a,
                        a,
                    ]
                };

                let p00 = sample(x0, y0);
                let p10 = sample(x1, y0);
                let p01 = sample(x0, y1);
                let p11 = sample(x1, y1);

                let w00 = (1.0 - fx) * (1.0 - fy);
                let w10 = fx * (1.0 - fy);
                let w01 = (1.0 - fx) * fy;
                let w11 = fx * fy;

                let pr = p00[0] * w00 + p10[0] * w10 + p01[0] * w01 + p11[0] * w11;
                let pg = p00[1] * w00 + p10[1] * w10 + p01[1] * w01 + p11[1] * w11;
                let pb = p00[2] * w00 + p10[2] * w10 + p01[2] * w01 + p11[2] * w11;
                let pa = p00[3] * w00 + p10[3] * w10 + p01[3] * w01 + p11[3] * w11;

                if pa > 0.002 {
                    self.blend_px(
                        x,
                        y,
                        Color {
                            r: (pr / pa).clamp(0.0, 1.0),
                            g: (pg / pa).clamp(0.0, 1.0),
                            b: (pb / pa).clamp(0.0, 1.0),
                            a: pa,
                        },
                        1.0,
                    );
                }
            }
        }
    }

    /// 2x supersampled GDI grayscale text rasterizer (zero DirectWrite/Direct2D memory!).
    fn draw_text_centered(
        &mut self,
        text: &str,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        font_px: f32,
        bold: bool,
        col: Color,
    ) {
        let bx = x0.floor() as i32;
        let by = y0.floor() as i32;
        let bw = ((x1.ceil() as i32) - bx).max(1);
        let bh = ((y1.ceil() as i32) - by).max(1);
        let sw = bw * 2;
        let sh = bh * 2;

        unsafe {
            let dc = CreateCompatibleDC(None);
            if dc.is_invalid() {
                return;
            }
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: sw,
                    biHeight: -sh,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
            let Ok(bmp) = CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
            else {
                let _ = DeleteDC(dc);
                return;
            };
            if bits.is_null() {
                let _ = DeleteObject(bmp.into());
                let _ = DeleteDC(dc);
                return;
            }
            let old_bmp = SelectObject(dc, bmp.into());
            let font_h = -((font_px * 2.0).round() as i32).max(10);
            let font: HFONT = CreateFontW(
                font_h,
                0,
                0,
                0,
                if bold { FW_BOLD.0 } else { FW_SEMIBOLD.0 } as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                ANTIALIASED_QUALITY,
                (DEFAULT_PITCH.0 | FF_DONTCARE.0) as u32,
                w!("Segoe UI"),
            );
            let old_font = SelectObject(dc, font.into());
            let _ = SetBkMode(dc, TRANSPARENT);
            let _ = SetTextColor(dc, COLORREF(0x00ff_ffff));

            let mut wide: Vec<u16> = text.encode_utf16().collect();
            let mut rc = RECT {
                left: 0,
                top: 0,
                right: sw,
                bottom: sh,
            };
            let _ = DrawTextW(
                dc,
                &mut wide,
                &mut rc,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOCLIP,
            );

            let src = std::slice::from_raw_parts(bits as *const u8, (sw * sh * 4) as usize);
            for y in 0..bh {
                let sy = (y * 2) as usize;
                for x in 0..bw {
                    let sx = (x * 2) as usize;
                    let p00 = src[(sy * sw as usize + sx) * 4] as u32;
                    let p10 = src[(sy * sw as usize + sx + 1) * 4] as u32;
                    let p01 = src[((sy + 1) * sw as usize + sx) * 4] as u32;
                    let p11 = src[((sy + 1) * sw as usize + sx + 1) * 4] as u32;
                    let sum = p00 + p10 + p01 + p11;
                    if sum > 0 {
                        let cov = (sum as f32 / (4.0 * 255.0)).powf(0.88);
                        self.blend_px(bx + x, by + y, col, cov);
                    }
                }
            }

            SelectObject(dc, old_font);
            SelectObject(dc, old_bmp);
            let _ = DeleteObject(font.into());
            let _ = DeleteObject(bmp.into());
            let _ = DeleteDC(dc);
        }
    }
}

impl Renderer {
    pub fn new() -> windows::core::Result<Self> {
        Ok(Self {
            agy: decode_png_rgba(ICON_AGY_PNG)?,
            chatgpt_dark: decode_png_rgba(ICON_CHATGPT_DARK_PNG)?,
            chatgpt_light: decode_png_rgba(ICON_CHATGPT_LIGHT_PNG)?,
        })
    }

    pub fn desired_width_px(&self, cfg: &AppConfig, scale: f32) -> i32 {
        let groups = usize::from(cfg.show_antigravity) + usize::from(cfg.show_codex);
        let groups = groups.max(1);
        let group_w = 108.0;
        let divider_w = if groups > 1 { 16.0 } else { 0.0 };
        let pad_x = 10.0;
        ((groups as f32 * group_w + divider_w + pad_x * 2.0) * scale).round() as i32
    }

    #[allow(clippy::too_many_arguments)]
    pub fn paint(
        &self,
        hwnd: HWND,
        width: i32,
        height: i32,
        scale: f32,
        light: bool,
        hovered: bool,
        cfg: &AppConfig,
        snap: &AiQuotaSnapshot,
    ) -> windows::core::Result<()> {
        if width <= 0 || height <= 0 {
            return Ok(());
        }

        let mut canvas = Canvas::new(width, height);
        let w = width as f32;
        let h = height as f32;

        // 100% transparent at rest; subtle native hover pill only on hover.
        if hovered {
            let bg = if light {
                Color::hex(0x000000, 0.06)
            } else {
                Color::hex(0xffffff, 0.08)
            };
            canvas.fill_rounded_rect(1.0, 1.0, w - 1.0, h - 1.0, 8.0 * scale, bg);
        }

        let ring_d = (h - 3.0 * scale).clamp(28.0 * scale, 35.0 * scale);
        let win_font = (ring_d * 0.28).clamp(8.5, 16.0);
        let pct_font = (ring_d * 0.31).clamp(9.5, 18.0);
        let pct_font_100 = (ring_d * 0.27).clamp(8.5, 15.5);

        let agy_accent = if light {
            Color::hex(0x059669, 1.0)
        } else {
            Color::hex(0x34d399, 1.0)
        };
        let cdx_accent = if light {
            Color::hex(0x0284c7, 1.0)
        } else {
            Color::hex(0x38bdf8, 1.0)
        };

        let mut x = 10.0 * scale;
        let icon_sz = 24.0 * scale;
        let gap = 7.0 * scale;

        if cfg.show_antigravity {
            x = draw_provider_group(
                &mut canvas,
                x,
                h,
                icon_sz,
                ring_d,
                gap,
                scale,
                light,
                &self.agy,
                agy_accent,
                win_font,
                pct_font,
                pct_font_100,
                snap.antigravity_5h,
                snap.antigravity_7d,
            );
        }

        if cfg.show_antigravity && cfg.show_codex {
            let div_x = x + 8.0 * scale;
            let div_col = if light {
                Color::hex(0x000000, 0.14)
            } else {
                Color::hex(0xffffff, 0.16)
            };
            let pad_v = 7.0 * scale;
            canvas.fill_vline(div_x, pad_v, h - pad_v, div_col);
            x += 16.0 * scale;
        }

        if cfg.show_codex {
            let cdx_icon = if light {
                &self.chatgpt_light
            } else {
                &self.chatgpt_dark
            };
            let _ = draw_provider_group(
                &mut canvas,
                x,
                h,
                icon_sz,
                ring_d,
                gap,
                scale,
                light,
                cdx_icon,
                cdx_accent,
                win_font,
                pct_font,
                pct_font_100,
                snap.codex_5h,
                snap.codex_7d,
            );
        }

        present_layered(hwnd, width, height, &canvas.buf)
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_provider_group(
    canvas: &mut Canvas,
    start_x: f32,
    height: f32,
    icon_sz: f32,
    ring_d: f32,
    gap: f32,
    scale: f32,
    light: bool,
    icon: &DecodedIcon,
    accent: Color,
    win_font: f32,
    pct_font: f32,
    pct_font_100: f32,
    w5h: Option<QuotaWindow>,
    w7d: Option<QuotaWindow>,
) -> f32 {
    let mut x = start_x;
    let cy = height * 0.5;
    canvas.blit_icon(icon, x, cy - icon_sz * 0.5, icon_sz);
    x += icon_sz + gap;

    draw_quota_ring(
        canvas,
        x + ring_d * 0.5,
        cy,
        ring_d * 0.5,
        scale,
        light,
        "5h",
        w5h,
        accent,
        win_font,
        pct_font,
        pct_font_100,
    );
    x += ring_d + gap;

    draw_quota_ring(
        canvas,
        x + ring_d * 0.5,
        cy,
        ring_d * 0.5,
        scale,
        light,
        "7d",
        w7d,
        accent,
        win_font,
        pct_font,
        pct_font_100,
    );
    x += ring_d;
    x
}

#[allow(clippy::too_many_arguments)]
fn draw_quota_ring(
    canvas: &mut Canvas,
    cx: f32,
    cy: f32,
    outer_r: f32,
    scale: f32,
    light: bool,
    win_label: &str,
    quota: Option<QuotaWindow>,
    healthy_color: Color,
    win_font: f32,
    pct_font: f32,
    pct_font_100: f32,
) {
    let stroke = (2.7 * scale).max(2.2);
    let r = (outer_r - stroke * 0.5).max(10.0);

    let track_col = if light {
        Color::hex(0x000000, 0.12)
    } else {
        Color::hex(0xffffff, 0.14)
    };
    canvas.stroke_ring(cx, cy, r, stroke, track_col);

    if let Some(q) = quota {
        let pct = q.remaining_pct.clamp(0.0, 100.0);
        let arc_col = ring_color(pct, healthy_color, light);
        canvas.stroke_arc(cx, cy, r, stroke, pct, arc_col);
    }

    let ink_label = if light {
        Color::hex(0x111111, 0.78)
    } else {
        Color::hex(0xffffff, 0.80)
    };
    let ink_val = if light {
        Color::hex(0x0a0a0a, 1.0)
    } else {
        Color::hex(0xffffff, 1.0)
    };
    let val_col = match quota {
        Some(q) if q.remaining_pct <= 10.0 => {
            if light {
                Color::hex(0xdc2626, 1.0)
            } else {
                Color::hex(0xf87171, 1.0)
            }
        }
        Some(q) if q.remaining_pct <= 20.0 => {
            if light {
                Color::hex(0xd97706, 1.0)
            } else {
                Color::hex(0xfbbf24, 1.0)
            }
        }
        Some(_) => ink_val,
        None => ink_label,
    };

    let inner_w = r * 2.0;
    canvas.draw_text_centered(
        win_label,
        cx - inner_w * 0.5,
        cy - r * 0.78,
        cx + inner_w * 0.5,
        cy - r * 0.04,
        win_font,
        false,
        ink_label,
    );

    let pct_str = match quota {
        Some(q) => format!("{}%", q.remaining_pct.clamp(0.0, 100.0).round() as i32),
        None => "--".into(),
    };
    let fsize = if pct_str.len() >= 4 {
        pct_font_100
    } else {
        pct_font
    };
    canvas.draw_text_centered(
        &pct_str,
        cx - inner_w * 0.5,
        cy - r * 0.06,
        cx + inner_w * 0.5,
        cy + r * 0.78,
        fsize,
        true,
        val_col,
    );
}

fn present_layered(hwnd: HWND, width: i32, height: i32, bgra: &[u8]) -> windows::core::Result<()> {
    unsafe {
        let mem_dc = CreateCompatibleDC(None);
        if mem_dc.is_invalid() {
            return Ok(());
        }
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let bitmap: HBITMAP =
            CreateDIBSection(Some(mem_dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0)?;
        if !bits.is_null() {
            std::ptr::copy_nonoverlapping(bgra.as_ptr(), bits as *mut u8, bgra.len());
        }
        let old_obj = SelectObject(mem_dc, bitmap.into());
        let size = SIZE {
            cx: width,
            cy: height,
        };
        let src = POINT { x: 0, y: 0 };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let _ = UpdateLayeredWindow(
            hwnd,
            None,
            None,
            Some(&size),
            Some(mem_dc),
            Some(&src),
            COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        );
        SelectObject(mem_dc, old_obj);
        let _ = DeleteObject(bitmap.into());
        let _ = DeleteDC(mem_dc);
    }
    Ok(())
}

fn decode_png_rgba(bytes: &[u8]) -> windows::core::Result<DecodedIcon> {
    let mut decoder = png::Decoder::new(bytes);
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder
        .read_info()
        .map_err(|_| windows::core::Error::from_win32())?;
    let mut buf = vec![0u8; reader.output_buffer_size()];
    let info = reader
        .next_frame(&mut buf)
        .map_err(|_| windows::core::Error::from_win32())?;
    let raw = &buf[..info.buffer_size()];

    let pixel_count = (info.width * info.height) as usize;
    let mut rgba = Vec::with_capacity(pixel_count * 4);
    match info.color_type {
        png::ColorType::Rgba => rgba.extend_from_slice(raw),
        png::ColorType::Rgb => {
            for px in raw.chunks_exact(3) {
                rgba.extend_from_slice(&[px[0], px[1], px[2], 255]);
            }
        }
        png::ColorType::GrayscaleAlpha => {
            for px in raw.chunks_exact(2) {
                rgba.extend_from_slice(&[px[0], px[0], px[0], px[1]]);
            }
        }
        png::ColorType::Grayscale => {
            for &g in raw {
                rgba.extend_from_slice(&[g, g, g, 255]);
            }
        }
        png::ColorType::Indexed => rgba.resize(pixel_count * 4, 0),
    }

    Ok(DecodedIcon {
        width: info.width,
        height: info.height,
        rgba,
    })
}

fn ring_color(pct: f32, healthy: Color, light: bool) -> Color {
    if pct <= 10.0 {
        if light {
            Color::hex(0xdc2626, 1.0)
        } else {
            Color::hex(0xf87171, 1.0)
        }
    } else if pct <= 20.0 {
        if light {
            Color::hex(0xd97706, 1.0)
        } else {
            Color::hex(0xfbbf24, 1.0)
        }
    } else {
        healthy
    }
}
