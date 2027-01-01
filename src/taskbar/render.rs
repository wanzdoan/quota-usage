//! Ultra-lightweight pure-CPU premultiplied BGRA renderer (zero Direct2D/DirectWrite/COM):
//! - Analytic SDF anti-aliased rounded rects, rings, open arcs, circles, and progress bars
//! - Bilinear-filtered embedded official Antigravity, ChatGPT, and App PNG icons
//! - 2x supersampled GDI grayscale text compositing (Segoe UI)
//! - 5 taskbar display styles: Rings, Bars, Pills, Arcs, Segments
//! - Shared Canvas primitives reused by the native Settings popover.

use std::f32::consts::{FRAC_PI_2, PI, TAU};

use windows::Win32::Foundation::{COLORREF, HWND, POINT, RECT, SIZE};
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, ANTIALIASED_QUALITY, BI_RGB, BITMAPINFO, BITMAPINFOHEADER,
    BLENDFUNCTION, CLIP_DEFAULT_PRECIS, CreateCompatibleDC, CreateDIBSection, CreateFontW,
    DEFAULT_CHARSET, DEFAULT_PITCH, DIB_RGB_COLORS, DT_CENTER, DT_LEFT, DT_NOCLIP, DT_NOPREFIX,
    DT_RIGHT, DT_SINGLELINE, DT_VCENTER, DeleteDC, DeleteObject, DrawTextW, FF_DONTCARE, FW_BOLD,
    FW_MEDIUM, FW_SEMIBOLD, HBITMAP, HFONT, OUT_DEFAULT_PRECIS, SelectObject, SetBkMode,
    SetTextColor, TRANSPARENT,
};
use windows::Win32::UI::WindowsAndMessaging::{ULW_ALPHA, UpdateLayeredWindow};
use windows::core::w;

use crate::config::{AppConfig, DisplayStyle};
use crate::quota::{AiQuotaSnapshot, QuotaWindow};
use crate::taskbar::anim::TaskbarAnimState;

const ICON_AGY_PNG: &[u8] = include_bytes!("../../assets/antigravity.png");
const ICON_CHATGPT_DARK_PNG: &[u8] = include_bytes!("../../assets/chatgpt_dark.png");
const ICON_CHATGPT_LIGHT_PNG: &[u8] = include_bytes!("../../assets/chatgpt_light.png");
const ICON_CLAUDE_PNG: &[u8] = include_bytes!("../../assets/claude.png");
const ICON_APP_PNG: &[u8] = include_bytes!("../../assets/quota_usage.png");

pub(crate) struct DecodedIcon {
    pub width: u32,
    pub height: u32,
    /// Straight RGBA8 pixels.
    pub rgba: Vec<u8>,
}

pub struct Renderer {
    pub(crate) agy: DecodedIcon,
    pub(crate) chatgpt_dark: DecodedIcon,
    pub(crate) chatgpt_light: DecodedIcon,
    pub(crate) claude: DecodedIcon,
    pub(crate) app_icon: DecodedIcon,
}

#[derive(Clone, Copy)]
pub(crate) struct Color {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl Color {
    pub const fn hex(hex: u32, a: f32) -> Self {
        Self {
            r: ((hex >> 16) & 0xff) as f32 / 255.0,
            g: ((hex >> 8) & 0xff) as f32 / 255.0,
            b: (hex & 0xff) as f32 / 255.0,
            a,
        }
    }

    #[inline]
    pub const fn with_alpha(self, a: f32) -> Self {
        Self { a, ..self }
    }

    #[inline]
    pub fn lerp(self, other: Self, t: f32) -> Self {
        let t = t.clamp(0.0, 1.0);
        Self {
            r: self.r + (other.r - self.r) * t,
            g: self.g + (other.g - self.g) * t,
            b: self.b + (other.b - self.b) * t,
            a: self.a + (other.a - self.a) * t,
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum TextAlign {
    Left,
    Center,
    Right,
}

#[derive(Clone, Copy)]
pub(crate) enum FontWeight {
    Medium,
    SemiBold,
    Bold,
}

pub(crate) struct Canvas {
    pub w: i32,
    pub h: i32,
    /// Premultiplied BGRA8 pixels.
    pub buf: Vec<u8>,
}

impl Canvas {
    pub fn new(w: i32, h: i32) -> Self {
        Self {
            w,
            h,
            buf: vec![0u8; (w.max(1) * h.max(1) * 4) as usize],
        }
    }

    #[inline]
    pub fn blend_px(&mut self, x: i32, y: i32, col: Color, cov: f32) {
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

    pub fn fill_rounded_rect(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        radius: f32,
        col: Color,
    ) {
        if x1 <= x0 || y1 <= y0 || col.a <= 0.001 {
            return;
        }
        let r = radius.min((x1 - x0) * 0.5).min((y1 - y0) * 0.5).max(0.0);
        let cx = (x0 + x1) * 0.5;
        let cy = (y0 + y1) * 0.5;
        let hx = ((x1 - x0) * 0.5 - r).max(0.0);
        let hy = ((y1 - y0) * 0.5 - r).max(0.0);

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
                let outside = (qx.max(0.0).hypot(qy.max(0.0))) + qx.max(qy).min(0.0) - r;
                let cov = (0.5 - outside).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.blend_px(x, y, col, cov);
                }
            }
        }
    }

    /// Fills a progress portion `[x0, x0 + fill_w]` clipped cleanly inside the rounded pill `[x0, y0, x1, y1]`.
    pub fn fill_rounded_progress(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        radius: f32,
        pct: f32,
        col: Color,
    ) {
        let pct = pct.clamp(0.0, 100.0);
        if pct <= 0.4 || x1 <= x0 || y1 <= y0 || col.a <= 0.001 {
            return;
        }
        let fill_x1 = x0 + (x1 - x0) * (pct / 100.0);
        let r = radius.min((x1 - x0) * 0.5).min((y1 - y0) * 0.5).max(0.0);
        let cx = (x0 + x1) * 0.5;
        let cy = (y0 + y1) * 0.5;
        let hx = ((x1 - x0) * 0.5 - r).max(0.0);
        let hy = ((y1 - y0) * 0.5 - r).max(0.0);

        let min_x = (x0.floor() as i32 - 1).max(0);
        let max_x = (fill_x1.ceil() as i32 + 1).min(self.w - 1);
        let min_y = (y0.floor() as i32 - 1).max(0);
        let max_y = (y1.ceil() as i32 + 1).min(self.h - 1);

        for y in min_y..=max_y {
            let py = y as f32 + 0.5;
            let qy = (py - cy).abs() - hy;
            for x in min_x..=max_x {
                let px = x as f32 + 0.5;
                let qx = (px - cx).abs() - hx;
                let pill_sdf = (qx.max(0.0).hypot(qy.max(0.0))) + qx.max(qy).min(0.0) - r;
                let clip_cov = (0.5 - pill_sdf).clamp(0.0, 1.0);
                if clip_cov <= 0.0 {
                    continue;
                }
                let right_cov = (fill_x1 - px + 0.5).clamp(0.0, 1.0);
                let cov = clip_cov * right_cov;
                if cov > 0.0 {
                    self.blend_px(x, y, col, cov);
                }
            }
        }
    }

    pub fn stroke_rounded_rect(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        radius: f32,
        stroke: f32,
        col: Color,
    ) {
        if x1 <= x0 || y1 <= y0 || col.a <= 0.001 {
            return;
        }
        let half_s = stroke * 0.5;
        let r = radius.min((x1 - x0) * 0.5).min((y1 - y0) * 0.5).max(0.0);
        let cx = (x0 + x1) * 0.5;
        let cy = (y0 + y1) * 0.5;
        let hx = ((x1 - x0) * 0.5 - r).max(0.0);
        let hy = ((y1 - y0) * 0.5 - r).max(0.0);

        let min_x = ((x0 - half_s).floor() as i32 - 1).max(0);
        let max_x = ((x1 + half_s).ceil() as i32 + 1).min(self.w - 1);
        let min_y = ((y0 - half_s).floor() as i32 - 1).max(0);
        let max_y = ((y1 + half_s).ceil() as i32 + 1).min(self.h - 1);

        for y in min_y..=max_y {
            let py = y as f32 + 0.5;
            let qy = (py - cy).abs() - hy;
            for x in min_x..=max_x {
                let px = x as f32 + 0.5;
                let qx = (px - cx).abs() - hx;
                let sdf = (qx.max(0.0).hypot(qy.max(0.0))) + qx.max(qy).min(0.0) - r;
                let d = sdf.abs() - half_s;
                let cov = (0.5 - d).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.blend_px(x, y, col, cov);
                }
            }
        }
    }

    /// Soft drop shadow around a rounded rectangle (analytic smoothstep falloff).
    pub fn draw_shadow_rounded_rect(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        radius: f32,
        blur: f32,
        max_alpha: f32,
    ) {
        let r = radius.min((x1 - x0) * 0.5).min((y1 - y0) * 0.5).max(0.0);
        let cx = (x0 + x1) * 0.5;
        let cy = (y0 + y1) * 0.5;
        let hx = ((x1 - x0) * 0.5 - r).max(0.0);
        let hy = ((y1 - y0) * 0.5 - r).max(0.0);

        let min_x = ((x0 - blur).floor() as i32).max(0);
        let max_x = ((x1 + blur).ceil() as i32).min(self.w - 1);
        let min_y = ((y0 - blur).floor() as i32).max(0);
        let max_y = ((y1 + blur).ceil() as i32).min(self.h - 1);

        let col = Color::hex(0x000000, max_alpha);
        for y in min_y..=max_y {
            let py = y as f32 + 0.5;
            let qy = (py - cy).abs() - hy;
            for x in min_x..=max_x {
                let px = x as f32 + 0.5;
                let qx = (px - cx).abs() - hx;
                let outside = (qx.max(0.0).hypot(qy.max(0.0))) + qx.max(qy).min(0.0) - r;
                if outside >= 0.0 && outside < blur {
                    let t = 1.0 - (outside / blur);
                    let cov = t * t * (3.0 - 2.0 * t);
                    self.blend_px(x, y, col, cov);
                }
            }
        }
    }

    pub fn fill_circle(&mut self, cx: f32, cy: f32, r: f32, col: Color) {
        let bound = r + 1.5;
        let min_x = ((cx - bound).floor() as i32).max(0);
        let max_x = ((cx + bound).ceil() as i32).min(self.w - 1);
        let min_y = ((cy - bound).floor() as i32).max(0);
        let max_y = ((cy + bound).ceil() as i32).min(self.h - 1);
        for y in min_y..=max_y {
            let dy = (y as f32 + 0.5) - cy;
            for x in min_x..=max_x {
                let dx = (x as f32 + 0.5) - cx;
                let d = dx.hypot(dy) - r;
                let cov = (0.5 - d).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.blend_px(x, y, col, cov);
                }
            }
        }
    }

    pub fn fill_vline(&mut self, x: f32, y0: f32, y1: f32, col: Color) {
        let xi = x.round() as i32;
        let min_y = (y0.floor() as i32).max(0);
        let max_y = (y1.ceil() as i32).min(self.h - 1);
        for y in min_y..=max_y {
            self.blend_px(xi, y, col, 1.0);
        }
    }

    pub fn fill_hline(&mut self, x0: f32, x1: f32, y: f32, col: Color) {
        let yi = y.round() as i32;
        let min_x = (x0.floor() as i32).max(0);
        let max_x = (x1.ceil() as i32).min(self.w - 1);
        for x in min_x..=max_x {
            self.blend_px(x, yi, col, 1.0);
        }
    }

    /// Analytic anti-aliased full circle ring.
    pub fn stroke_ring(&mut self, cx: f32, cy: f32, r: f32, stroke: f32, col: Color) {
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

    /// Analytic SDF anti-aliased clockwise arc with rounded caps starting at `start_a` for `sweep` radians.
    pub fn stroke_arc_range(
        &mut self,
        cx: f32,
        cy: f32,
        r: f32,
        stroke: f32,
        start_a: f32,
        sweep: f32,
        col: Color,
    ) {
        if sweep >= TAU - 0.01 {
            self.stroke_ring(cx, cy, r, stroke, col);
            return;
        }
        if sweep <= 0.01 {
            return;
        }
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
                let mut rel = dy.atan2(dx) - start_a;
                while rel < 0.0 {
                    rel += TAU;
                }
                while rel >= TAU {
                    rel -= TAU;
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

    /// Analytic SDF clockwise progress arc starting at 12 o'clock.
    pub fn stroke_arc(&mut self, cx: f32, cy: f32, r: f32, stroke: f32, pct: f32, col: Color) {
        if pct >= 99.5 {
            self.stroke_ring(cx, cy, r, stroke, col);
            return;
        }
        if pct <= 0.5 {
            return;
        }
        self.stroke_arc_range(cx, cy, r, stroke, -FRAC_PI_2, (pct / 100.0) * TAU, col);
    }

    /// Bilinear-filtered icon blit.
    pub fn blit_icon(&mut self, icon: &DecodedIcon, dst_x: f32, dst_y: f32, dst_sz: f32) {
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

    /// 2x supersampled GDI grayscale text rasterizer with alignment and weight support.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_text(
        &mut self,
        text: &str,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        font_px: f32,
        weight: FontWeight,
        align: TextAlign,
        col: Color,
    ) {
        if text.is_empty() || x1 <= x0 || y1 <= y0 || col.a <= 0.001 {
            return;
        }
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
            let fw = match weight {
                FontWeight::Medium => FW_MEDIUM.0,
                FontWeight::SemiBold => FW_SEMIBOLD.0,
                FontWeight::Bold => FW_BOLD.0,
            } as i32;
            let font: HFONT = CreateFontW(
                font_h,
                0,
                0,
                0,
                fw,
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
            let align_flag = match align {
                TextAlign::Left => DT_LEFT,
                TextAlign::Center => DT_CENTER,
                TextAlign::Right => DT_RIGHT,
            };
            let _ = DrawTextW(
                dc,
                &mut wide,
                &mut rc,
                align_flag | DT_VCENTER | DT_SINGLELINE | DT_NOCLIP | DT_NOPREFIX,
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

    pub fn draw_text_centered(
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
        self.draw_text(
            text,
            x0,
            y0,
            x1,
            y1,
            font_px,
            if bold {
                FontWeight::Bold
            } else {
                FontWeight::SemiBold
            },
            TextAlign::Center,
            col,
        );
    }

    /// Multiplies entire premultiplied buffer alpha by `alpha` (for smooth transitions).
    pub fn multiply_alpha(&mut self, alpha: f32) {
        let a = alpha.clamp(0.0, 1.0);
        if a >= 0.999 {
            return;
        }
        for px in self.buf.chunks_exact_mut(4) {
            px[0] = (px[0] as f32 * a + 0.5) as u8;
            px[1] = (px[1] as f32 * a + 0.5) as u8;
            px[2] = (px[2] as f32 * a + 0.5) as u8;
            px[3] = (px[3] as f32 * a + 0.5) as u8;
        }
    }
}

impl Renderer {
    pub fn new() -> windows::core::Result<Self> {
        Ok(Self {
            agy: decode_png_rgba(ICON_AGY_PNG)?,
            chatgpt_dark: decode_png_rgba(ICON_CHATGPT_DARK_PNG)?,
            chatgpt_light: decode_png_rgba(ICON_CHATGPT_LIGHT_PNG)?,
            claude: decode_png_rgba(ICON_CLAUDE_PNG)?,
            app_icon: decode_png_rgba(ICON_APP_PNG)?,
        })
    }

    pub fn desired_width_px(&self, cfg: &AppConfig, scale: f32) -> i32 {
        let groups = (usize::from(cfg.show_antigravity)
            + usize::from(cfg.show_codex)
            + usize::from(cfg.show_claude))
        .max(1);
        let group_w = match cfg.display_style {
            DisplayStyle::Rings => 108.0,
            DisplayStyle::Bars => 104.0,
            DisplayStyle::Pills => 128.0,
            DisplayStyle::Arcs => 110.0,
            DisplayStyle::Segments => 116.0,
        };
        let divider_w = if groups > 1 {
            16.0 * (groups - 1) as f32
        } else {
            0.0
        };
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
        anim: &TaskbarAnimState,
        cfg: &AppConfig,
        snap: &AiQuotaSnapshot,
    ) -> windows::core::Result<()> {
        if width <= 0 || height <= 0 {
            return Ok(());
        }

        let mut canvas = Canvas::new(width, height);
        let w = width as f32;
        let h = height as f32;

        // 100% transparent at rest; smooth ease-out hover pill + subtle press inset.
        let hover_t = anim.hover.current.clamp(0.0, 1.0);
        let press_t = anim.press.current.clamp(0.0, 1.0);
        if hover_t > 0.004 || press_t > 0.004 {
            let inset = 1.0 + press_t * 1.4 * scale;
            let bg_alpha = if light {
                0.065 * hover_t + 0.04 * press_t
            } else {
                0.085 * hover_t + 0.05 * press_t
            };
            let bg = if light {
                Color::hex(0x000000, bg_alpha)
            } else {
                Color::hex(0xffffff, bg_alpha)
            };
            canvas.fill_rounded_rect(inset, inset, w - inset, h - inset, 8.0 * scale, bg);
        }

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
        let cld_accent = if light {
            Color::hex(0xc85a32, 1.0)
        } else {
            Color::hex(0xe88b68, 1.0)
        };

        // Animated quota values (still preserve None when unavailable).
        let a5 = snap.antigravity_5h.map(|q| QuotaWindow {
            remaining_pct: anim.agy_5h.current,
            resets_at: q.resets_at,
        });
        let a7 = snap.antigravity_7d.map(|q| QuotaWindow {
            remaining_pct: anim.agy_7d.current,
            resets_at: q.resets_at,
        });
        let c5 = snap.codex_5h.map(|q| QuotaWindow {
            remaining_pct: anim.cdx_5h.current,
            resets_at: q.resets_at,
        });
        let c7 = snap.codex_7d.map(|q| QuotaWindow {
            remaining_pct: anim.cdx_7d.current,
            resets_at: q.resets_at,
        });
        let l5 = snap.claude_5h.map(|q| QuotaWindow {
            remaining_pct: anim.cld_5h.current,
            resets_at: q.resets_at,
        });
        let l7 = snap.claude_7d.map(|q| QuotaWindow {
            remaining_pct: anim.cld_7d.current,
            resets_at: q.resets_at,
        });

        let mut x = 10.0 * scale;
        let pscale = anim.press_scale();
        let icon_sz = 23.0 * scale * pscale;
        let cdx_icon = if light {
            &self.chatgpt_light
        } else {
            &self.chatgpt_dark
        };
        let div_col = if light {
            Color::hex(0x000000, 0.14)
        } else {
            Color::hex(0xffffff, 0.16)
        };
        let pad_v = 8.0 * scale;

        let providers = [
            (cfg.show_antigravity, &self.agy, agy_accent, a5, a7),
            (cfg.show_codex, cdx_icon, cdx_accent, c5, c7),
            (cfg.show_claude, &self.claude, cld_accent, l5, l7),
        ];

        let mut drawn = 0usize;
        for (show, icon, accent, w5h, w7d) in providers {
            if !show {
                continue;
            }
            if drawn > 0 {
                let div_x = x + 8.0 * scale;
                canvas.fill_vline(div_x, pad_v, h - pad_v, div_col);
                x += 16.0 * scale;
            }
            x = draw_provider_by_style(
                &mut canvas,
                cfg.display_style,
                x,
                h,
                icon_sz,
                scale,
                light,
                icon,
                accent,
                w5h,
                w7d,
            );
            drawn += 1;
        }

        // Smooth fade-in on style switch (from 0.35 -> 1.0, never jarring pop).
        let reveal = 0.35 + 0.65 * anim.style_reveal.current.clamp(0.0, 1.0);
        if reveal < 0.995 {
            canvas.multiply_alpha(reveal);
        }

        present_layered(hwnd, width, height, &canvas.buf, None)
    }

    /// Renders a crisp mini vector preview of a `DisplayStyle` inside a Settings card.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn draw_style_preview(
        &self,
        canvas: &mut Canvas,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        scale: f32,
        light: bool,
        style: DisplayStyle,
    ) {
        let accent = if light {
            Color::hex(0x059669, 1.0)
        } else {
            Color::hex(0x34d399, 1.0)
        };
        let track = if light {
            Color::hex(0x000000, 0.12)
        } else {
            Color::hex(0xffffff, 0.14)
        };
        let ink = if light {
            Color::hex(0x111111, 0.85)
        } else {
            Color::hex(0xffffff, 0.88)
        };
        let cx = x + w * 0.5;
        let cy = y + h * 0.5;

        match style {
            DisplayStyle::Rings => {
                let r = (h * 0.36).clamp(8.0 * scale, 13.0 * scale);
                let st = (2.2 * scale).max(1.8);
                let dx = r + 4.0 * scale;
                canvas.stroke_ring(cx - dx, cy, r, st, track);
                canvas.stroke_arc(cx - dx, cy, r, st, 82.0, accent);
                canvas.stroke_ring(cx + dx, cy, r, st, track);
                canvas.stroke_arc(cx + dx, cy, r, st, 54.0, accent);
                canvas.draw_text_centered(
                    "5h",
                    cx - dx - r,
                    cy - r,
                    cx - dx + r,
                    cy + r,
                    7.5 * scale,
                    true,
                    ink,
                );
                canvas.draw_text_centered(
                    "7d",
                    cx + dx - r,
                    cy - r,
                    cx + dx + r,
                    cy + r,
                    7.5 * scale,
                    true,
                    ink,
                );
            }
            DisplayStyle::Bars => {
                let bw = (w * 0.78).min(56.0 * scale);
                let bh = (7.5 * scale).max(6.0);
                let bx = cx - bw * 0.5;
                let y1 = cy - bh - 2.0 * scale;
                let y2 = cy + 2.0 * scale;
                canvas.fill_rounded_rect(bx, y1, bx + bw, y1 + bh, bh * 0.5, track);
                canvas.fill_rounded_progress(bx, y1, bx + bw, y1 + bh, bh * 0.5, 84.0, accent);
                canvas.fill_rounded_rect(bx, y2, bx + bw, y2 + bh, bh * 0.5, track);
                canvas.fill_rounded_progress(
                    bx,
                    y2,
                    bx + bw,
                    y2 + bh,
                    bh * 0.5,
                    58.0,
                    accent.with_alpha(0.85),
                );
            }
            DisplayStyle::Pills => {
                let pw = (w * 0.39).min(28.0 * scale);
                let ph = (15.0 * scale).max(12.0);
                let gap = 4.0 * scale;
                let pill_bg = if light {
                    Color::hex(0x000000, 0.06)
                } else {
                    Color::hex(0xffffff, 0.09)
                };
                let x1 = cx - pw - gap * 0.5;
                let x2 = cx + gap * 0.5;
                let py = cy - ph * 0.5;
                for (px, pct, lbl) in [(x1, 86.0, "5h"), (x2, 62.0, "7d")] {
                    canvas.fill_rounded_rect(px, py, px + pw, py + ph, 5.0 * scale, pill_bg);
                    canvas.fill_rounded_progress(
                        px + 2.0 * scale,
                        py + ph - 3.0 * scale,
                        px + pw - 2.0 * scale,
                        py + ph - 1.0 * scale,
                        1.0 * scale,
                        pct,
                        accent,
                    );
                    canvas.draw_text_centered(
                        lbl,
                        px,
                        py,
                        px + pw,
                        py + ph - 2.0 * scale,
                        7.5 * scale,
                        true,
                        ink,
                    );
                }
            }
            DisplayStyle::Arcs => {
                let r = (h * 0.36).clamp(8.0 * scale, 13.0 * scale);
                let st = (2.2 * scale).max(1.8);
                let dx = r + 4.0 * scale;
                let start = 150.0_f32.to_radians();
                let span = 240.0_f32.to_radians();
                canvas.stroke_arc_range(cx - dx, cy + 1.0 * scale, r, st, start, span, track);
                canvas.stroke_arc_range(
                    cx - dx,
                    cy + 1.0 * scale,
                    r,
                    st,
                    start,
                    span * 0.82,
                    accent,
                );
                canvas.stroke_arc_range(cx + dx, cy + 1.0 * scale, r, st, start, span, track);
                canvas.stroke_arc_range(
                    cx + dx,
                    cy + 1.0 * scale,
                    r,
                    st,
                    start,
                    span * 0.55,
                    accent,
                );
            }
            DisplayStyle::Segments => {
                let segs = 6;
                let seg_w = 5.5 * scale;
                let seg_h = 5.5 * scale;
                let gap = 2.0 * scale;
                let total_w = segs as f32 * seg_w + (segs - 1) as f32 * gap;
                let sx = cx - total_w * 0.5;
                for (row, filled) in [(0, 5), (1, 3)] {
                    let ry = if row == 0 {
                        cy - seg_h - 2.0 * scale
                    } else {
                        cy + 2.0 * scale
                    };
                    for i in 0..segs {
                        let rx = sx + i as f32 * (seg_w + gap);
                        let c = if i < filled { accent } else { track };
                        canvas.fill_rounded_rect(rx, ry, rx + seg_w, ry + seg_h, 1.5 * scale, c);
                    }
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_provider_by_style(
    canvas: &mut Canvas,
    style: DisplayStyle,
    start_x: f32,
    height: f32,
    icon_sz: f32,
    scale: f32,
    light: bool,
    icon: &DecodedIcon,
    accent: Color,
    w5h: Option<QuotaWindow>,
    w7d: Option<QuotaWindow>,
) -> f32 {
    match style {
        DisplayStyle::Rings => {
            draw_style_rings(canvas, start_x, height, icon_sz, scale, light, icon, accent, w5h, w7d)
        }
        DisplayStyle::Bars => {
            draw_style_bars(canvas, start_x, height, icon_sz, scale, light, icon, accent, w5h, w7d)
        }
        DisplayStyle::Pills => {
            draw_style_pills(canvas, start_x, height, icon_sz, scale, light, icon, accent, w5h, w7d)
        }
        DisplayStyle::Arcs => {
            draw_style_arcs(canvas, start_x, height, icon_sz, scale, light, icon, accent, w5h, w7d)
        }
        DisplayStyle::Segments => {
            draw_style_segments(canvas, start_x, height, icon_sz, scale, light, icon, accent, w5h, w7d)
        }
    }
}

/// Style 1: Rings — Icon + 2 circular progress rings with `5h`/% and `7d`/% inside.
#[allow(clippy::too_many_arguments)]
fn draw_style_rings(
    canvas: &mut Canvas,
    start_x: f32,
    height: f32,
    icon_sz: f32,
    scale: f32,
    light: bool,
    icon: &DecodedIcon,
    accent: Color,
    w5h: Option<QuotaWindow>,
    w7d: Option<QuotaWindow>,
) -> f32 {
    let ring_d = (height - 3.0 * scale).clamp(28.0 * scale, 35.0 * scale);
    let win_font = (ring_d * 0.28).clamp(8.5, 16.0);
    let pct_font = (ring_d * 0.31).clamp(9.5, 18.0);
    let pct_font_100 = (ring_d * 0.27).clamp(8.5, 15.5);
    let gap = 7.0 * scale;

    let mut x = start_x;
    let cy = height * 0.5;
    canvas.blit_icon(icon, x, cy - icon_sz * 0.5, icon_sz);
    x += icon_sz + gap;

    for (label, quota) in [("5h", w5h), ("7d", w7d)] {
        let cx = x + ring_d * 0.5;
        let outer_r = ring_d * 0.5;
        let stroke = (2.7 * scale).max(2.2);
        let r = (outer_r - stroke * 0.5).max(10.0);

        let track_col = track_color(light);
        canvas.stroke_ring(cx, cy, r, stroke, track_col);
        if let Some(q) = quota {
            let pct = q.remaining_pct.clamp(0.0, 100.0);
            canvas.stroke_arc(cx, cy, r, stroke, pct, quota_color(pct, accent, light));
        }

        let inner_w = r * 2.0;
        canvas.draw_text_centered(
            label,
            cx - inner_w * 0.5,
            cy - r * 0.78,
            cx + inner_w * 0.5,
            cy - r * 0.04,
            win_font,
            false,
            ink_muted(light),
        );

        let pct_str = format_pct(quota);
        let fsize = if pct_str.len() >= 4 { pct_font_100 } else { pct_font };
        canvas.draw_text_centered(
            &pct_str,
            cx - inner_w * 0.5,
            cy - r * 0.06,
            cx + inner_w * 0.5,
            cy + r * 0.78,
            fsize,
            true,
            value_ink(quota, light),
        );
        x += ring_d + gap;
    }
    x - gap
}

/// Style 2: Horizontal Bars — Icon + 2 stacked horizontal progress bars (`5h 100%` on top bar, `7d 85%` on bottom bar).
#[allow(clippy::too_many_arguments)]
fn draw_style_bars(
    canvas: &mut Canvas,
    start_x: f32,
    height: f32,
    icon_sz: f32,
    scale: f32,
    light: bool,
    icon: &DecodedIcon,
    accent: Color,
    w5h: Option<QuotaWindow>,
    w7d: Option<QuotaWindow>,
) -> f32 {
    let mut x = start_x;
    let cy = height * 0.5;
    let gap = 7.0 * scale;
    canvas.blit_icon(icon, x, cy - icon_sz * 0.5, icon_sz);
    x += icon_sz + gap;

    let bar_w = 74.0 * scale;
    let bar_h = ((height - 9.0 * scale) * 0.5).clamp(13.5 * scale, 16.5 * scale);
    let row_gap = 3.5 * scale;
    let total_h = bar_h * 2.0 + row_gap;
    let top_y = cy - total_h * 0.5;
    let radius = bar_h * 0.38;
    let font_px = (bar_h * 0.66).clamp(9.0, 14.5);

    let track_bg = if light {
        Color::hex(0x000000, 0.09)
    } else {
        Color::hex(0xffffff, 0.12)
    };
    let track_border = if light {
        Color::hex(0x000000, 0.08)
    } else {
        Color::hex(0xffffff, 0.10)
    };

    for (idx, (label, quota)) in [("5h", w5h), ("7d", w7d)].into_iter().enumerate() {
        let y0 = top_y + idx as f32 * (bar_h + row_gap);
        let y1 = y0 + bar_h;

        canvas.fill_rounded_rect(x, y0, x + bar_w, y1, radius, track_bg);
        if let Some(q) = quota {
            let pct = q.remaining_pct.clamp(0.0, 100.0);
            let fill_col = quota_color(pct, accent, light).with_alpha(if light { 0.30 } else { 0.38 });
            canvas.fill_rounded_progress(x, y0, x + bar_w, y1, radius, pct, fill_col);
            // Crisp vibrant bottom accent line inside the bar showing exact progress edge.
            let line_h = (2.0 * scale).max(1.5);
            canvas.fill_rounded_progress(
                x,
                y1 - line_h,
                x + bar_w,
                y1,
                radius,
                pct,
                quota_color(pct, accent, light),
            );
        }
        canvas.stroke_rounded_rect(x, y0, x + bar_w, y1, radius, 1.0, track_border);

        let pad_in = 5.0 * scale;
        canvas.draw_text(
            label,
            x + pad_in,
            y0,
            x + bar_w * 0.45,
            y1 - 1.0 * scale,
            font_px * 0.92,
            FontWeight::SemiBold,
            TextAlign::Left,
            ink_muted(light),
        );
        let pct_str = format_pct(quota);
        canvas.draw_text(
            &pct_str,
            x + bar_w * 0.36,
            y0,
            x + bar_w - pad_in,
            y1 - 1.0 * scale,
            font_px,
            FontWeight::Bold,
            TextAlign::Right,
            value_ink(quota, light),
        );
    }

    x + bar_w
}

/// Style 3: Capsule Pills — Icon + 2 sleek side-by-side frosted pills with micro-progress underline.
#[allow(clippy::too_many_arguments)]
fn draw_style_pills(
    canvas: &mut Canvas,
    start_x: f32,
    height: f32,
    icon_sz: f32,
    scale: f32,
    light: bool,
    icon: &DecodedIcon,
    accent: Color,
    w5h: Option<QuotaWindow>,
    w7d: Option<QuotaWindow>,
) -> f32 {
    let mut x = start_x;
    let cy = height * 0.5;
    let gap = 6.0 * scale;
    canvas.blit_icon(icon, x, cy - icon_sz * 0.5, icon_sz);
    x += icon_sz + gap;

    let pill_w = 46.0 * scale;
    let pill_h = (height - 8.0 * scale).clamp(26.0 * scale, 32.0 * scale);
    let y0 = cy - pill_h * 0.5;
    let y1 = y0 + pill_h;
    let radius = 7.5 * scale;

    let pill_bg = if light {
        Color::hex(0x000000, 0.055)
    } else {
        Color::hex(0xffffff, 0.085)
    };
    let pill_border = if light {
        Color::hex(0x000000, 0.10)
    } else {
        Color::hex(0xffffff, 0.12)
    };
    let bar_track = if light {
        Color::hex(0x000000, 0.10)
    } else {
        Color::hex(0xffffff, 0.14)
    };

    for (label, quota) in [("5h", w5h), ("7d", w7d)] {
        canvas.fill_rounded_rect(x, y0, x + pill_w, y1, radius, pill_bg);
        canvas.stroke_rounded_rect(x, y0, x + pill_w, y1, radius, 1.0, pill_border);

        // Micro-progress bar tucked cleanly at the bottom of the pill.
        let bar_pad = 5.0 * scale;
        let bar_h = (2.6 * scale).max(2.0);
        let by1 = y1 - 3.2 * scale;
        let by0 = by1 - bar_h;
        canvas.fill_rounded_rect(x + bar_pad, by0, x + pill_w - bar_pad, by1, bar_h * 0.5, bar_track);
        if let Some(q) = quota {
            let pct = q.remaining_pct.clamp(0.0, 100.0);
            canvas.fill_rounded_progress(
                x + bar_pad,
                by0,
                x + pill_w - bar_pad,
                by1,
                bar_h * 0.5,
                pct,
                quota_color(pct, accent, light),
            );
        }

        // Top row: label left + bold % right (or centered stacked if tight).
        canvas.draw_text(
            label,
            x + 4.5 * scale,
            y0 + 1.0 * scale,
            x + pill_w - 4.5 * scale,
            y0 + pill_h * 0.46,
            (9.0 * scale).clamp(8.5, 13.0),
            FontWeight::SemiBold,
            TextAlign::Center,
            ink_muted(light),
        );
        let pct_str = format_pct(quota);
        canvas.draw_text(
            &pct_str,
            x + 2.0 * scale,
            y0 + pill_h * 0.36,
            x + pill_w - 2.0 * scale,
            by0 - 0.5 * scale,
            (10.8 * scale).clamp(9.5, 16.0),
            FontWeight::Bold,
            TextAlign::Center,
            value_ink(quota, light),
        );

        x += pill_w + gap;
    }

    x - gap
}

/// Style 4: Open Speedometer Arcs — Icon + 2 open 240° gauge arcs with bold % centered and 5h/7d in the bottom notch.
#[allow(clippy::too_many_arguments)]
fn draw_style_arcs(
    canvas: &mut Canvas,
    start_x: f32,
    height: f32,
    icon_sz: f32,
    scale: f32,
    light: bool,
    icon: &DecodedIcon,
    accent: Color,
    w5h: Option<QuotaWindow>,
    w7d: Option<QuotaWindow>,
) -> f32 {
    let gauge_d = (height - 2.0 * scale).clamp(30.0 * scale, 36.0 * scale);
    let gap = 7.0 * scale;
    let start_a = 150.0_f32.to_radians();
    let max_sweep = 240.0_f32.to_radians();

    let mut x = start_x;
    let cy = height * 0.5 + 1.0 * scale;
    canvas.blit_icon(icon, x, height * 0.5 - icon_sz * 0.5, icon_sz);
    x += icon_sz + gap;

    for (label, quota) in [("5h", w5h), ("7d", w7d)] {
        let cx = x + gauge_d * 0.5;
        let stroke = (2.8 * scale).max(2.2);
        let r = (gauge_d * 0.5 - stroke * 0.5).max(10.0);

        canvas.stroke_arc_range(cx, cy, r, stroke, start_a, max_sweep, track_color(light));
        if let Some(q) = quota {
            let pct = q.remaining_pct.clamp(0.0, 100.0);
            let sweep = max_sweep * (pct / 100.0);
            canvas.stroke_arc_range(
                cx,
                cy,
                r,
                stroke,
                start_a,
                sweep,
                quota_color(pct, accent, light),
            );
        }

        let pct_str = format_pct(quota);
        let pct_font = if pct_str.len() >= 4 {
            (gauge_d * 0.28).clamp(8.5, 14.5)
        } else {
            (gauge_d * 0.33).clamp(9.5, 17.0)
        };
        canvas.draw_text_centered(
            &pct_str,
            cx - r,
            cy - r * 0.58,
            cx + r,
            cy + r * 0.38,
            pct_font,
            true,
            value_ink(quota, light),
        );
        // Window tag nestled cleanly in the open bottom arc notch.
        canvas.draw_text_centered(
            label,
            cx - r,
            cy + r * 0.34,
            cx + r,
            cy + r * 1.05,
            (gauge_d * 0.25).clamp(8.0, 13.5),
            false,
            ink_muted(light),
        );

        x += gauge_d + gap;
    }

    x - gap
}

/// Style 5: Segmented Telemetry LED Blocks — Icon + 2 stacked rows (`5h` + 8 micro-segments + `%`, `7d` + 8 micro-segments + `%`).
#[allow(clippy::too_many_arguments)]
fn draw_style_segments(
    canvas: &mut Canvas,
    start_x: f32,
    height: f32,
    icon_sz: f32,
    scale: f32,
    light: bool,
    icon: &DecodedIcon,
    accent: Color,
    w5h: Option<QuotaWindow>,
    w7d: Option<QuotaWindow>,
) -> f32 {
    let mut x = start_x;
    let cy = height * 0.5;
    let gap = 7.0 * scale;
    canvas.blit_icon(icon, x, cy - icon_sz * 0.5, icon_sz);
    x += icon_sz + gap;

    let row_h = ((height - 10.0 * scale) * 0.5).clamp(13.0 * scale, 16.0 * scale);
    let row_gap = 3.5 * scale;
    let top_y = cy - (row_h * 2.0 + row_gap) * 0.5;
    let label_w = 17.0 * scale;
    let seg_count = 8;
    let seg_w = 3.8 * scale;
    let seg_gap = 1.6 * scale;
    let seg_h = (row_h * 0.62).clamp(7.0, 11.5);
    let segs_total_w = seg_count as f32 * seg_w + (seg_count - 1) as f32 * seg_gap;
    let pct_w = 27.0 * scale;
    let font_px = (row_h * 0.72).clamp(9.0, 14.5);

    let off_col = if light {
        Color::hex(0x000000, 0.11)
    } else {
        Color::hex(0xffffff, 0.14)
    };

    for (idx, (label, quota)) in [("5h", w5h), ("7d", w7d)].into_iter().enumerate() {
        let y0 = top_y + idx as f32 * (row_h + row_gap);
        let y1 = y0 + row_h;
        let rcy = (y0 + y1) * 0.5;

        canvas.draw_text(
            label,
            x,
            y0,
            x + label_w,
            y1,
            font_px * 0.9,
            FontWeight::SemiBold,
            TextAlign::Left,
            ink_muted(light),
        );

        let sx0 = x + label_w + 2.0 * scale;
        let sy0 = rcy - seg_h * 0.5;
        let sy1 = sy0 + seg_h;

        let pct = quota.map_or(0.0, |q| q.remaining_pct.clamp(0.0, 100.0));
        let on_col = quota_color(pct, accent, light);
        let exact_lit = (pct / 100.0) * seg_count as f32;

        for i in 0..seg_count {
            let rx = sx0 + i as f32 * (seg_w + seg_gap);
            let frac = (exact_lit - i as f32).clamp(0.0, 1.0);
            let col = if quota.is_some() && frac > 0.02 {
                off_col.lerp(on_col, frac)
            } else {
                off_col
            };
            canvas.fill_rounded_rect(rx, sy0, rx + seg_w, sy1, 1.4 * scale, col);
        }

        let px0 = sx0 + segs_total_w + 3.0 * scale;
        let pct_str = format_pct(quota);
        canvas.draw_text(
            &pct_str,
            px0,
            y0,
            px0 + pct_w,
            y1,
            font_px,
            FontWeight::Bold,
            TextAlign::Right,
            value_ink(quota, light),
        );
    }

    x + label_w + 2.0 * scale + segs_total_w + 3.0 * scale + pct_w
}

pub(crate) fn present_layered(
    hwnd: HWND,
    width: i32,
    height: i32,
    bgra: &[u8],
    pos: Option<POINT>,
) -> windows::core::Result<()> {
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
            pos.as_ref().map(|p| p as *const POINT),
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

#[inline]
fn format_pct(quota: Option<QuotaWindow>) -> String {
    match quota {
        Some(q) => format!("{}%", q.remaining_pct.clamp(0.0, 100.0).round() as i32),
        None => "--".into(),
    }
}

#[inline]
fn track_color(light: bool) -> Color {
    if light {
        Color::hex(0x000000, 0.12)
    } else {
        Color::hex(0xffffff, 0.14)
    }
}

#[inline]
fn ink_muted(light: bool) -> Color {
    if light {
        Color::hex(0x111111, 0.72)
    } else {
        Color::hex(0xffffff, 0.76)
    }
}

#[inline]
fn value_ink(quota: Option<QuotaWindow>, light: bool) -> Color {
    match quota {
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
        Some(_) => {
            if light {
                Color::hex(0x0a0a0a, 1.0)
            } else {
                Color::hex(0xffffff, 1.0)
            }
        }
        None => ink_muted(light),
    }
}

pub(crate) fn quota_color(pct: f32, healthy: Color, light: bool) -> Color {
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

// Keep PI imported only if needed for future angle math.
const _: f32 = PI;
