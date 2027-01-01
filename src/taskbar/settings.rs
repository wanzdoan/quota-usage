//! Modern, clean, compact native Settings popover rendered with our pure-Rust SDF + GDI engine.
//! Follows Emil Kowalski's design engineering principles:
//! - Origin-aware entrance/exit anchored above the taskbar widget (scale 0.95 -> 1.0, cubic-bezier(0.23, 1, 0.32, 1))
//! - Press feedback (scale 0.97 on active buttons/cards)
//! - Smooth interruptible animated toggle switches
//! - Zero WebView2 / Direct2D memory overhead and 0% idle CPU.

use std::time::Instant;

use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_ESCAPE,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::w;

use crate::config::{self, AppConfig, DisplayStyle};
use crate::quota::{AiQuotaSnapshot, QuotaWindow, format_countdown, unix_now};
use crate::taskbar::anim::{SmoothValue, ease_out_strong};
use crate::taskbar::geometry::TaskbarMetrics;
use crate::taskbar::render::{Canvas, Color, FontWeight, Renderer, TextAlign, present_layered};

pub const WM_SETTINGS_ACTION: u32 = WM_APP + 20;

// Action codes sent via WPARAM of WM_SETTINGS_ACTION back to the taskbar window.
pub const ACT_STYLE_BASE: usize = 100; // + 0..4
pub const ACT_TOGGLE_AGY: usize = 201;
pub const ACT_TOGGLE_CDX: usize = 202;
pub const ACT_TOGGLE_CLAUDE: usize = 208;
pub const ACT_TOGGLE_AUTOSTART: usize = 203;
pub const ACT_OFFSET_LEFT: usize = 204;
pub const ACT_OFFSET_RIGHT: usize = 205;
pub const ACT_OFFSET_RESET: usize = 206;
pub const ACT_REFRESH: usize = 207;

const TIMER_ANIM: usize = 42;
const ANIM_FRAME_MS: u32 = 16;

const CARD_W_LOGICAL: f32 = 384.0;
const CARD_H_LOGICAL: f32 = 468.0;
const SHADOW_PAD_LOGICAL: f32 = 14.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HitId {
    Close,
    Refresh,
    Style(usize),
    ToggleAgy,
    ToggleCdx,
    ToggleClaude,
    ToggleAutostart,
    OffsetLeft,
    OffsetRight,
    OffsetReset,
}

#[derive(Clone, Copy)]
struct HitRect {
    id: HitId,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
}

impl HitRect {
    fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x0 && x <= self.x1 && y >= self.y0 && y <= self.y1
    }
}

pub struct SettingsPopover {
    pub hwnd: HWND,
    owner: HWND,
    visible: bool,
    closing: bool,
    anim_start: Instant,
    anim_dur_ms: f32,
    progress: f32, // 0.0 = hidden, 1.0 = fully open
    scale: f32,
    light: bool,
    anchor_x: i32,
    anchor_bottom_y: i32,
    win_w: i32,
    win_h: i32,
    hovered: Option<HitId>,
    pressed: Option<HitId>,
    tracking_mouse: bool,
    timer_running: bool,
    hits: Vec<HitRect>,
    // Smooth toggle switch states (0.0 = off, 1.0 = on)
    sw_agy: SmoothValue,
    sw_cdx: SmoothValue,
    sw_cld: SmoothValue,
    sw_auto: SmoothValue,
    last_tick: Instant,
    refresh_flash: SmoothValue,
}

impl SettingsPopover {
    pub fn create(
        hinstance: HINSTANCE,
        owner: HWND,
        cfg: &AppConfig,
        wnd_proc: WNDPROC,
    ) -> windows::core::Result<Self> {
        let class_name = w!("QuotaUsageSettingsPopover");
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: wnd_proc,
            hInstance: hinstance,
            hCursor: unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default(),
            lpszClassName: class_name,
            ..Default::default()
        };
        unsafe { RegisterClassExW(&wc) };

        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                class_name,
                w!("Quota Usage Settings"),
                WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                None,
                Some(hinstance),
                None,
            )
        }?;

        let autostart = config::is_autostart_enabled();
        Ok(Self {
            hwnd,
            owner,
            visible: false,
            closing: false,
            anim_start: Instant::now(),
            anim_dur_ms: 185.0,
            progress: 0.0,
            scale: 1.0,
            light: false,
            anchor_x: 0,
            anchor_bottom_y: 0,
            win_w: 1,
            win_h: 1,
            hovered: None,
            pressed: None,
            tracking_mouse: false,
            timer_running: false,
            hits: Vec::with_capacity(16),
            sw_agy: SmoothValue::new(if cfg.show_antigravity { 1.0 } else { 0.0 }, 22.0, 0.005),
            sw_cdx: SmoothValue::new(if cfg.show_codex { 1.0 } else { 0.0 }, 22.0, 0.005),
            sw_cld: SmoothValue::new(if cfg.show_claude { 1.0 } else { 0.0 }, 22.0, 0.005),
            sw_auto: SmoothValue::new(if autostart { 1.0 } else { 0.0 }, 22.0, 0.005),
            last_tick: Instant::now(),
            refresh_flash: SmoothValue::new(0.0, 8.0, 0.005),
        })
    }

    pub fn is_open(&self) -> bool {
        self.visible && !self.closing
    }

    pub fn toggle(
        &mut self,
        metrics: &TaskbarMetrics,
        widget_screen_x: i32,
        renderer: &Renderer,
        cfg: &AppConfig,
        snap: &AiQuotaSnapshot,
    ) {
        if self.is_open() {
            self.begin_close();
        } else {
            self.open(metrics, widget_screen_x, renderer, cfg, snap);
        }
    }

    pub fn open(
        &mut self,
        metrics: &TaskbarMetrics,
        widget_screen_x: i32,
        renderer: &Renderer,
        cfg: &AppConfig,
        snap: &AiQuotaSnapshot,
    ) {
        self.scale = metrics.scale;
        self.light = metrics.light_theme;
        self.win_w = ((CARD_W_LOGICAL + SHADOW_PAD_LOGICAL * 2.0) * self.scale).round() as i32;
        self.win_h = ((CARD_H_LOGICAL + SHADOW_PAD_LOGICAL * 2.0) * self.scale).round() as i32;

        let pad_px = (SHADOW_PAD_LOGICAL * self.scale).round() as i32;
        let gap_px = (8.0 * self.scale).round() as i32;
        let min_x = metrics.visible_rect.left - pad_px + (8.0 * self.scale).round() as i32;
        let max_x = (metrics.visible_rect.right - self.win_w + pad_px - (8.0 * self.scale).round() as i32)
            .max(min_x);
        self.anchor_x = (widget_screen_x - pad_px).clamp(min_x, max_x);
        self.anchor_bottom_y = (metrics.visible_rect.top - gap_px + pad_px).max(self.win_h);

        self.sw_agy.snap(if cfg.show_antigravity { 1.0 } else { 0.0 });
        self.sw_cdx.snap(if cfg.show_codex { 1.0 } else { 0.0 });
        self.sw_cld.snap(if cfg.show_claude { 1.0 } else { 0.0 });
        self.sw_auto
            .snap(if config::is_autostart_enabled() { 1.0 } else { 0.0 });

        self.visible = true;
        self.closing = false;
        self.progress = 0.0;
        self.hovered = None;
        self.pressed = None;
        self.anim_start = Instant::now();
        self.anim_dur_ms = 185.0;
        self.last_tick = Instant::now();

        self.paint(renderer, cfg, snap);
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_SHOW);
            let _ = SetForegroundWindow(self.hwnd);
        }
        self.start_timer();
    }

    pub fn begin_close(&mut self) {
        if !self.visible || self.closing {
            return;
        }
        self.closing = true;
        self.anim_start = Instant::now();
        self.anim_dur_ms = 125.0;
        self.hovered = None;
        self.pressed = None;
        self.start_timer();
    }

    pub fn sync_toggles(&mut self, cfg: &AppConfig) {
        self.sw_agy.set_target(if cfg.show_antigravity { 1.0 } else { 0.0 });
        self.sw_cdx.set_target(if cfg.show_codex { 1.0 } else { 0.0 });
        self.sw_cld.set_target(if cfg.show_claude { 1.0 } else { 0.0 });
        self.sw_auto
            .set_target(if config::is_autostart_enabled() { 1.0 } else { 0.0 });
        self.last_tick = Instant::now();
        if self.visible {
            self.start_timer();
        }
    }

    pub fn trigger_refresh_feedback(&mut self) {
        self.refresh_flash.snap(1.0);
        self.refresh_flash.set_target(0.0);
        self.last_tick = Instant::now();
        if self.visible {
            self.start_timer();
        }
    }

    fn start_timer(&mut self) {
        if !self.timer_running {
            unsafe {
                let _ = SetTimer(Some(self.hwnd), TIMER_ANIM, ANIM_FRAME_MS, None);
            }
            self.timer_running = true;
        }
    }

    fn stop_timer(&mut self) {
        if self.timer_running {
            unsafe {
                let _ = KillTimer(Some(self.hwnd), TIMER_ANIM);
            }
            self.timer_running = false;
        }
    }

    pub fn handle_message(
        &mut self,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        renderer: &Renderer,
        cfg: &AppConfig,
        snap: &AiQuotaSnapshot,
    ) -> Option<LRESULT> {
        match msg {
            WM_TIMER if wparam.0 == TIMER_ANIM => {
                self.on_tick(renderer, cfg, snap);
                Some(LRESULT(0))
            }
            WM_ACTIVATE => {
                let active_state = (wparam.0 & 0xffff) as u32;
                if active_state == WA_INACTIVE {
                    self.begin_close();
                }
                Some(LRESULT(0))
            }
            WM_KEYDOWN if wparam.0 == VK_ESCAPE.0 as usize => {
                self.begin_close();
                Some(LRESULT(0))
            }
            WM_MOUSEMOVE => {
                if !self.tracking_mouse {
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: self.hwnd,
                        dwHoverTime: 0,
                    };
                    if unsafe { TrackMouseEvent(&mut tme) }.is_ok() {
                        self.tracking_mouse = true;
                    }
                }
                let (mx, my) = unpack_lparam_xy(lparam);
                let next = self.hit_test(mx, my);
                if next != self.hovered {
                    self.hovered = next;
                    self.paint(renderer, cfg, snap);
                }
                Some(LRESULT(0))
            }
            WM_MOUSELEAVE => {
                self.tracking_mouse = false;
                if self.hovered.is_some() || self.pressed.is_some() {
                    self.hovered = None;
                    self.pressed = None;
                    self.paint(renderer, cfg, snap);
                }
                Some(LRESULT(0))
            }
            WM_LBUTTONDOWN => {
                let (mx, my) = unpack_lparam_xy(lparam);
                self.pressed = self.hit_test(mx, my);
                if self.pressed.is_some() {
                    self.paint(renderer, cfg, snap);
                }
                Some(LRESULT(0))
            }
            WM_LBUTTONUP => {
                let (mx, my) = unpack_lparam_xy(lparam);
                let up_hit = self.hit_test(mx, my);
                let down_hit = self.pressed.take();
                if let Some(hit) = down_hit {
                    if Some(hit) == up_hit {
                        self.dispatch_hit(hit);
                    }
                    self.paint(renderer, cfg, snap);
                }
                Some(LRESULT(0))
            }
            _ => None,
        }
    }

    fn dispatch_hit(&mut self, hit: HitId) {
        let action = match hit {
            HitId::Close => {
                self.begin_close();
                return;
            }
            HitId::Refresh => {
                self.trigger_refresh_feedback();
                ACT_REFRESH
            }
            HitId::Style(idx) => ACT_STYLE_BASE + idx,
            HitId::ToggleAgy => ACT_TOGGLE_AGY,
            HitId::ToggleCdx => ACT_TOGGLE_CDX,
            HitId::ToggleClaude => ACT_TOGGLE_CLAUDE,
            HitId::ToggleAutostart => ACT_TOGGLE_AUTOSTART,
            HitId::OffsetLeft => ACT_OFFSET_LEFT,
            HitId::OffsetRight => ACT_OFFSET_RIGHT,
            HitId::OffsetReset => ACT_OFFSET_RESET,
        };
        let _ = unsafe { PostMessageW(Some(self.owner), WM_SETTINGS_ACTION, WPARAM(action), LPARAM(0)) };
    }

    fn hit_test(&self, x: f32, y: f32) -> Option<HitId> {
        self.hits.iter().find(|h| h.contains(x, y)).map(|h| h.id)
    }

    fn on_tick(&mut self, renderer: &Renderer, cfg: &AppConfig, snap: &AiQuotaSnapshot) {
        let now = Instant::now();
        let dt = now.duration_since(self.last_tick).as_secs_f32();
        self.last_tick = now;

        let elapsed_ms = now.duration_since(self.anim_start).as_secs_f32() * 1000.0;
        let raw_t = (elapsed_ms / self.anim_dur_ms).clamp(0.0, 1.0);
        let eased = ease_out_strong(raw_t);

        let mut still_running = false;
        if self.closing {
            self.progress = (1.0 - eased).clamp(0.0, 1.0);
            if raw_t >= 1.0 {
                self.visible = false;
                self.closing = false;
                self.stop_timer();
                unsafe {
                    let _ = ShowWindow(self.hwnd, SW_HIDE);
                }
                return;
            }
            still_running = true;
        } else {
            self.progress = eased;
            if raw_t < 1.0 {
                still_running = true;
            }
        }

        still_running |= self.sw_agy.step(dt);
        still_running |= self.sw_cdx.step(dt);
        still_running |= self.sw_cld.step(dt);
        still_running |= self.sw_auto.step(dt);
        still_running |= self.refresh_flash.step(dt);

        self.paint(renderer, cfg, snap);

        if !still_running {
            self.stop_timer();
        }
    }

    pub fn paint(&mut self, renderer: &Renderer, cfg: &AppConfig, snap: &AiQuotaSnapshot) {
        if !self.visible || self.win_w <= 1 || self.win_h <= 1 {
            return;
        }

        let s = self.scale;
        let light = self.light;
        let mut canvas = Canvas::new(self.win_w, self.win_h);
        self.hits.clear();

        let pad = SHADOW_PAD_LOGICAL * s;
        let card_w = CARD_W_LOGICAL * s;
        let card_h = CARD_H_LOGICAL * s;

        // Origin-aware scale (0.95 -> 1.0) & upward slide (+7px -> 0) from taskbar bottom edge.
        let p = self.progress.clamp(0.0, 1.0);
        let pop_scale = 0.95 + 0.05 * p;
        let cx = pad + card_w * 0.5;
        let bottom_y = pad + card_h;
        let scaled_w = card_w * pop_scale;
        let scaled_h = card_h * pop_scale;
        let x0 = cx - scaled_w * 0.5;
        let y0 = bottom_y - scaled_h;
        let x1 = x0 + scaled_w;
        let y1 = bottom_y;
        let radius = 14.0 * s;

        // Soft elevation shadow.
        canvas.draw_shadow_rounded_rect(
            x0,
            y0 + 3.0 * s,
            x1,
            y1 + 3.0 * s,
            radius,
            12.0 * s,
            if light { 0.16 } else { 0.36 },
        );

        // Card surface + crisp 1px hairline border.
        let bg = if light {
            Color::hex(0xfafafc, 0.97)
        } else {
            Color::hex(0x18181b, 0.97)
        };
        let border = if light {
            Color::hex(0x000000, 0.10)
        } else {
            Color::hex(0xffffff, 0.11)
        };
        let surface_sub = if light {
            Color::hex(0x000000, 0.04)
        } else {
            Color::hex(0xffffff, 0.05)
        };
        let surface_hover = if light {
            Color::hex(0x000000, 0.075)
        } else {
            Color::hex(0xffffff, 0.095)
        };
        let ink_primary = if light {
            Color::hex(0x0f172a, 0.96)
        } else {
            Color::hex(0xf8fafc, 0.96)
        };
        let ink_secondary = if light {
            Color::hex(0x475569, 0.88)
        } else {
            Color::hex(0x94a3b8, 0.90)
        };
        let accent = if light {
            Color::hex(0x059669, 1.0)
        } else {
            Color::hex(0x34d399, 1.0)
        };
        let divider = if light {
            Color::hex(0x000000, 0.07)
        } else {
            Color::hex(0xffffff, 0.08)
        };

        canvas.fill_rounded_rect(x0, y0, x1, y1, radius, bg);
        canvas.stroke_rounded_rect(x0, y0, x1, y1, radius, 1.0, border);

        let inner_x = x0 + 16.0 * s;
        let inner_r = x1 - 16.0 * s;
        let inner_w = inner_r - inner_x;
        let mut cur_y = y0 + 14.0 * s;

        // ── Header ──
        let icon_sz = 20.0 * s;
        canvas.blit_icon(&renderer.app_icon, inner_x, cur_y + 2.0 * s, icon_sz);
        canvas.draw_text(
            "Quota Usage",
            inner_x + icon_sz + 8.0 * s,
            cur_y,
            inner_r - 92.0 * s,
            cur_y + 24.0 * s,
            14.5 * s,
            FontWeight::Bold,
            TextAlign::Left,
            ink_primary,
        );

        // Close button (×)
        let close_sz = 24.0 * s;
        let close_x0 = inner_r - close_sz;
        let close_y0 = cur_y;
        let close_hit = HitRect {
            id: HitId::Close,
            x0: close_x0,
            y0: close_y0,
            x1: close_x0 + close_sz,
            y1: close_y0 + close_sz,
        };
        self.hits.push(close_hit);
        let close_inset = if self.pressed == Some(HitId::Close) { 1.0 * s } else { 0.0 };
        if self.hovered == Some(HitId::Close) || self.pressed == Some(HitId::Close) {
            canvas.fill_rounded_rect(
                close_hit.x0 + close_inset,
                close_hit.y0 + close_inset,
                close_hit.x1 - close_inset,
                close_hit.y1 - close_inset,
                6.0 * s,
                surface_hover,
            );
        }
        canvas.draw_text_centered(
            "×",
            close_hit.x0,
            close_hit.y0 - 1.0 * s,
            close_hit.x1,
            close_hit.y1,
            15.5 * s,
            false,
            ink_secondary,
        );

        // Refresh button
        let ref_w = 56.0 * s;
        let ref_x0 = close_x0 - ref_w - 6.0 * s;
        let ref_hit = HitRect {
            id: HitId::Refresh,
            x0: ref_x0,
            y0: close_y0,
            x1: ref_x0 + ref_w,
            y1: close_y0 + close_sz,
        };
        self.hits.push(ref_hit);
        let ref_inset = if self.pressed == Some(HitId::Refresh) { 1.0 * s } else { 0.0 };
        let ref_bg = if self.refresh_flash.current > 0.05 {
            accent.with_alpha(0.18 * self.refresh_flash.current)
        } else if self.hovered == Some(HitId::Refresh) {
            surface_hover
        } else {
            surface_sub
        };
        canvas.fill_rounded_rect(
            ref_hit.x0 + ref_inset,
            ref_hit.y0 + ref_inset,
            ref_hit.x1 - ref_inset,
            ref_hit.y1 - ref_inset,
            6.0 * s,
            ref_bg,
        );
        canvas.draw_text_centered(
            if self.refresh_flash.current > 0.25 { "Synced" } else { "Refresh" },
            ref_hit.x0,
            ref_hit.y0,
            ref_hit.x1,
            ref_hit.y1,
            10.5 * s,
            false,
            if self.refresh_flash.current > 0.25 { accent } else { ink_secondary },
        );

        cur_y += 32.0 * s;
        canvas.fill_hline(inner_x, inner_r, cur_y, divider);
        cur_y += 10.0 * s;

        // ── Live Status Strip (3 compact provider cards with reset countdowns) ──
        let stat_gap = 6.0 * s;
        let stat_w = (inner_w - stat_gap * 2.0) / 3.0;
        let stat_h = 56.0 * s;
        let now = unix_now();
        let cdx_icon = if light {
            &renderer.chatgpt_light
        } else {
            &renderer.chatgpt_dark
        };
        draw_status_card(
            &mut canvas,
            inner_x,
            cur_y,
            stat_w,
            stat_h,
            s,
            light,
            &renderer.agy,
            "Antigravity",
            snap.antigravity_5h,
            snap.antigravity_7d,
            now,
            surface_sub,
            border,
            ink_primary,
            ink_secondary,
        );
        draw_status_card(
            &mut canvas,
            inner_x + stat_w + stat_gap,
            cur_y,
            stat_w,
            stat_h,
            s,
            light,
            cdx_icon,
            "Codex",
            snap.codex_5h,
            snap.codex_7d,
            now,
            surface_sub,
            border,
            ink_primary,
            ink_secondary,
        );
        draw_status_card(
            &mut canvas,
            inner_x + (stat_w + stat_gap) * 2.0,
            cur_y,
            stat_w,
            stat_h,
            s,
            light,
            &renderer.claude,
            "Claude",
            snap.claude_5h,
            snap.claude_7d,
            now,
            surface_sub,
            border,
            ink_primary,
            ink_secondary,
        );

        cur_y += stat_h + 14.0 * s;

        // ── Style Picker Section ──
        canvas.draw_text(
            "TASKBAR STYLE",
            inner_x,
            cur_y,
            inner_r,
            cur_y + 14.0 * s,
            9.5 * s,
            FontWeight::Bold,
            TextAlign::Left,
            ink_secondary,
        );
        cur_y += 18.0 * s;

        let card_gap = 7.0 * s;
        let style_h = 52.0 * s;

        // Row 1: Rings, Bars, Pills (3 equal cards)
        let row1_w = (inner_w - card_gap * 2.0) / 3.0;
        for (i, style) in DisplayStyle::ALL[0..3].iter().enumerate() {
            let cx0 = inner_x + i as f32 * (row1_w + card_gap);
            self.draw_style_card(
                &mut canvas,
                renderer,
                i,
                *style,
                cfg.display_style == *style,
                cx0,
                cur_y,
                row1_w,
                style_h,
                s,
                light,
                surface_sub,
                surface_hover,
                border,
                accent,
                ink_primary,
                ink_secondary,
            );
        }
        cur_y += style_h + card_gap;

        // Row 2: Arcs, Segments (2 equal cards)
        let row2_w = (inner_w - card_gap) / 2.0;
        for (j, style) in DisplayStyle::ALL[3..5].iter().enumerate() {
            let idx = 3 + j;
            let cx0 = inner_x + j as f32 * (row2_w + card_gap);
            self.draw_style_card(
                &mut canvas,
                renderer,
                idx,
                *style,
                cfg.display_style == *style,
                cx0,
                cur_y,
                row2_w,
                style_h,
                s,
                light,
                surface_sub,
                surface_hover,
                border,
                accent,
                ink_primary,
                ink_secondary,
            );
        }
        cur_y += style_h + 14.0 * s;

        // ── General Settings Section ──
        canvas.draw_text(
            "DISPLAY & SYSTEM",
            inner_x,
            cur_y,
            inner_r,
            cur_y + 14.0 * s,
            9.5 * s,
            FontWeight::Bold,
            TextAlign::Left,
            ink_secondary,
        );
        cur_y += 18.0 * s;

        let row_h = 34.0 * s;
        let toggles = [
            (HitId::ToggleAgy, "Show Antigravity (Gemini)", self.sw_agy.current),
            (HitId::ToggleCdx, "Show Codex (ChatGPT)", self.sw_cdx.current),
            (HitId::ToggleClaude, "Show Claude (Claude Code)", self.sw_cld.current),
            (HitId::ToggleAutostart, "Start with Windows", self.sw_auto.current),
        ];

        for (hit_id, label, sw_val) in toggles {
            let hit = HitRect {
                id: hit_id,
                x0: inner_x - 6.0 * s,
                y0: cur_y,
                x1: inner_r + 6.0 * s,
                y1: cur_y + row_h,
            };
            self.hits.push(hit);
            if self.hovered == Some(hit_id) {
                canvas.fill_rounded_rect(hit.x0, hit.y0, hit.x1, hit.y1, 8.0 * s, surface_sub);
            }
            canvas.draw_text(
                label,
                inner_x,
                cur_y,
                inner_r - 44.0 * s,
                cur_y + row_h,
                12.0 * s,
                FontWeight::Medium,
                TextAlign::Left,
                ink_primary,
            );
            draw_toggle_switch(
                &mut canvas,
                inner_r - 34.0 * s,
                cur_y + (row_h - 19.0 * s) * 0.5,
                34.0 * s,
                19.0 * s,
                sw_val,
                self.pressed == Some(hit_id),
                light,
                accent,
            );
            cur_y += row_h;
        }

        cur_y += 4.0 * s;
        canvas.fill_hline(inner_x, inner_r, cur_y, divider);
        cur_y += 8.0 * s;

        // ── Taskbar Offset Stepper Row ──
        let off_h = 28.0 * s;
        canvas.draw_text(
            "Taskbar Offset",
            inner_x,
            cur_y,
            inner_x + 110.0 * s,
            cur_y + off_h,
            12.0 * s,
            FontWeight::Medium,
            TextAlign::Left,
            ink_primary,
        );

        let btn_h = 24.0 * s;
        let btn_y = cur_y + (off_h - btn_h) * 0.5;
        let reset_w = 46.0 * s;
        let step_w = 28.0 * s;
        let val_w = 48.0 * s;

        let reset_x0 = inner_r - reset_w;
        let plus_x0 = reset_x0 - 6.0 * s - step_w;
        let val_x0 = plus_x0 - val_w;
        let minus_x0 = val_x0 - step_w;

        let stepper_buttons = [
            (HitId::OffsetLeft, "−", minus_x0, step_w),
            (HitId::OffsetRight, "+", plus_x0, step_w),
            (HitId::OffsetReset, "Reset", reset_x0, reset_w),
        ];
        for (id, text, bx, bw) in stepper_buttons {
            let hit = HitRect {
                id,
                x0: bx,
                y0: btn_y,
                x1: bx + bw,
                y1: btn_y + btn_h,
            };
            self.hits.push(hit);
            let inset = if self.pressed == Some(id) { 1.0 * s } else { 0.0 };
            let fill = if self.hovered == Some(id) || self.pressed == Some(id) {
                surface_hover
            } else {
                surface_sub
            };
            canvas.fill_rounded_rect(
                hit.x0 + inset,
                hit.y0 + inset,
                hit.x1 - inset,
                hit.y1 - inset,
                6.0 * s,
                fill,
            );
            canvas.stroke_rounded_rect(
                hit.x0 + inset,
                hit.y0 + inset,
                hit.x1 - inset,
                hit.y1 - inset,
                6.0 * s,
                1.0,
                border,
            );
            canvas.draw_text_centered(
                text,
                hit.x0,
                hit.y0,
                hit.x1,
                hit.y1,
                11.0 * s,
                false,
                ink_primary,
            );
        }

        let offset_label = format!("{}px", cfg.left_offset_px);
        canvas.draw_text_centered(
            &offset_label,
            val_x0,
            btn_y,
            val_x0 + val_w,
            btn_y + btn_h,
            11.0 * s,
            true,
            ink_secondary,
        );

        // Apply entrance/exit opacity & subtle slide-up from taskbar.
        canvas.multiply_alpha(p);
        let slide_y = ((1.0 - p) * 7.0 * s).round() as i32;
        let pos = POINT {
            x: self.anchor_x,
            y: self.anchor_bottom_y - self.win_h + slide_y,
        };
        let _ = present_layered(self.hwnd, self.win_w, self.win_h, &canvas.buf, Some(pos));
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_style_card(
        &mut self,
        canvas: &mut Canvas,
        renderer: &Renderer,
        idx: usize,
        style: DisplayStyle,
        selected: bool,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        s: f32,
        light: bool,
        surface_sub: Color,
        surface_hover: Color,
        border: Color,
        accent: Color,
        ink_primary: Color,
        ink_secondary: Color,
    ) {
        let hit_id = HitId::Style(idx);
        self.hits.push(HitRect {
            id: hit_id,
            x0: x,
            y0: y,
            x1: x + w,
            y1: y + h,
        });

        let pressed = self.pressed == Some(hit_id);
        let hovered = self.hovered == Some(hit_id);
        // Subtle scale(0.97) inset on active press.
        let inset = if pressed { 1.3 * s } else { 0.0 };
        let rx0 = x + inset;
        let ry0 = y + inset;
        let rx1 = x + w - inset;
        let ry1 = y + h - inset;

        let card_bg = if selected {
            accent.with_alpha(if light { 0.11 } else { 0.15 })
        } else if hovered {
            surface_hover
        } else {
            surface_sub
        };
        let card_border = if selected { accent } else { border };
        let stroke = if selected { 1.5 } else { 1.0 };

        canvas.fill_rounded_rect(rx0, ry0, rx1, ry1, 9.0 * s, card_bg);
        canvas.stroke_rounded_rect(rx0, ry0, rx1, ry1, 9.0 * s, stroke, card_border);

        // Mini live vector preview in upper 66% of card.
        renderer.draw_style_preview(
            canvas,
            rx0 + 4.0 * s,
            ry0 + 3.0 * s,
            (rx1 - rx0) - 8.0 * s,
            (ry1 - ry0) * 0.62,
            s,
            light,
            style,
        );

        // Label in bottom strip.
        canvas.draw_text_centered(
            style.label(),
            rx0,
            ry0 + (ry1 - ry0) * 0.64,
            rx1,
            ry1 - 2.0 * s,
            10.5 * s,
            selected,
            if selected { ink_primary } else { ink_secondary },
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_status_card(
    canvas: &mut Canvas,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    s: f32,
    _light: bool,
    icon: &crate::taskbar::render::DecodedIcon,
    name: &str,
    w5h: Option<QuotaWindow>,
    w7d: Option<QuotaWindow>,
    now: i64,
    bg: Color,
    border: Color,
    ink_primary: Color,
    ink_secondary: Color,
) {
    canvas.fill_rounded_rect(x, y, x + w, y + h, 9.0 * s, bg);
    canvas.stroke_rounded_rect(x, y, x + w, y + h, 9.0 * s, 1.0, border);

    let px = x + 9.0 * s;
    let icon_sz = 14.0 * s;
    canvas.blit_icon(icon, px, y + 7.5 * s, icon_sz);
    canvas.draw_text(
        name,
        px + icon_sz + 5.0 * s,
        y + 5.5 * s,
        x + w - 8.0 * s,
        y + 22.5 * s,
        11.0 * s,
        FontWeight::SemiBold,
        TextAlign::Left,
        ink_primary,
    );

    let fmt_row = |tag: &str, q: Option<QuotaWindow>| match q {
        Some(win) => {
            let cd = format_countdown(win.resets_at, now);
            if cd.is_empty() {
                format!("{tag}  {:.0}%", win.remaining_pct.round())
            } else {
                format!("{tag}  {:.0}% · {cd}", win.remaining_pct.round())
            }
        }
        None => format!("{tag}  --"),
    };

    canvas.draw_text(
        &fmt_row("5h", w5h),
        px,
        y + 23.0 * s,
        x + w - 8.0 * s,
        y + 37.5 * s,
        10.0 * s,
        FontWeight::Medium,
        TextAlign::Left,
        ink_secondary,
    );
    canvas.draw_text(
        &fmt_row("7d", w7d),
        px,
        y + 37.5 * s,
        x + w - 8.0 * s,
        y + 52.0 * s,
        10.0 * s,
        FontWeight::Medium,
        TextAlign::Left,
        ink_secondary,
    );
}

#[allow(clippy::too_many_arguments)]
fn draw_toggle_switch(
    canvas: &mut Canvas,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    t: f32,
    pressed: bool,
    light: bool,
    accent: Color,
) {
    let t = t.clamp(0.0, 1.0);
    let track_off = if light {
        Color::hex(0x000000, 0.16)
    } else {
        Color::hex(0xffffff, 0.18)
    };
    let track_col = track_off.lerp(accent, t);
    canvas.fill_rounded_rect(x, y, x + w, y + h, h * 0.5, track_col);

    let pad = 2.5 * (h / 19.0);
    let knob_r = (h - pad * 2.0) * 0.5 * if pressed { 0.92 } else { 1.0 };
    let min_cx = x + pad + (h - pad * 2.0) * 0.5;
    let max_cx = x + w - pad - (h - pad * 2.0) * 0.5;
    let cx = min_cx + (max_cx - min_cx) * t;
    let cy = y + h * 0.5;
    canvas.fill_circle(cx, cy, knob_r, Color::hex(0xffffff, 0.98));
}

#[inline]
fn unpack_lparam_xy(lparam: LPARAM) -> (f32, f32) {
    let x = (lparam.0 & 0xffff) as i16 as f32;
    let y = ((lparam.0 >> 16) & 0xffff) as i16 as f32;
    (x, y)
}
