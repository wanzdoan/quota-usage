//! Lightweight, zero-idle-CPU animation primitives following Emil Kowalski's motion principles:
//! - Custom strong ease-out: cubic-bezier(0.23, 1.0, 0.32, 1.0)
//! - Interruptible damped transitions for quota meters, hover, press, and popover entrance
//! - Stops ticking completely once settled (0% idle CPU).

use std::time::Instant;

use crate::quota::AiQuotaSnapshot;

/// Evaluates `cubic-bezier(x1, y1, x2, y2)` at normalized time `t` in `[0.0, 1.0]`.
#[inline]
pub fn cubic_bezier(t: f32, x1: f32, y1: f32, x2: f32, y2: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    if t <= 0.0 || t >= 1.0 {
        return t;
    }
    // Newton-Raphson solve for parameter u where Bx(u) = t.
    let mut u = t;
    for _ in 0..5 {
        let inv = 1.0 - u;
        let bx = 3.0 * inv * inv * u * x1 + 3.0 * inv * u * u * x2 + u * u * u;
        let dx = 3.0 * inv * inv * x1
            + 6.0 * inv * u * (x2 - x1)
            + 3.0 * u * u * (1.0 - x2);
        if dx.abs() < 1e-5 {
            break;
        }
        u = (u - (bx - t) / dx).clamp(0.0, 1.0);
    }
    let inv = 1.0 - u;
    3.0 * inv * inv * u * y1 + 3.0 * inv * u * u * y2 + u * u * u
}

/// Strong custom ease-out `cubic-bezier(0.23, 1, 0.32, 1)` for responsive UI motion.
#[inline]
pub fn ease_out_strong(t: f32) -> f32 {
    cubic_bezier(t, 0.23, 1.0, 0.32, 1.0)
}

/// Smooth interruptible value tracker using exponential decay toward target.
#[derive(Debug, Clone, Copy)]
pub struct SmoothValue {
    pub current: f32,
    pub target: f32,
    /// Decay rate (higher = snappier; ~18.0 ≈ 180ms settle).
    pub speed: f32,
    pub epsilon: f32,
}

impl SmoothValue {
    pub const fn new(initial: f32, speed: f32, epsilon: f32) -> Self {
        Self {
            current: initial,
            target: initial,
            speed,
            epsilon,
        }
    }

    pub fn set_target(&mut self, target: f32) {
        self.target = target;
    }

    pub fn snap(&mut self, value: f32) {
        self.current = value;
        self.target = value;
    }

    pub fn is_active(&self) -> bool {
        (self.target - self.current).abs() > self.epsilon
    }

    /// Advances by `dt` seconds. Returns true if still animating.
    pub fn step(&mut self, dt: f32) -> bool {
        let diff = self.target - self.current;
        if diff.abs() <= self.epsilon {
            self.current = self.target;
            return false;
        }
        let alpha = 1.0 - (-self.speed * dt.clamp(0.001, 0.05)).exp();
        self.current += diff * alpha;
        if (self.target - self.current).abs() <= self.epsilon {
            self.current = self.target;
            return false;
        }
        true
    }
}

/// Animated state for the taskbar widget (hover pill, press scale, quota meters, style transition).
pub struct TaskbarAnimState {
    pub hover: SmoothValue,
    pub press: SmoothValue,
    pub style_reveal: SmoothValue,
    pub agy_5h: SmoothValue,
    pub agy_7d: SmoothValue,
    pub cdx_5h: SmoothValue,
    pub cdx_7d: SmoothValue,
    pub cld_5h: SmoothValue,
    pub cld_7d: SmoothValue,
    pub initialized_quota: bool,
    last_tick: Instant,
}

impl TaskbarAnimState {
    pub fn new() -> Self {
        Self {
            hover: SmoothValue::new(0.0, 22.0, 0.004),
            press: SmoothValue::new(0.0, 28.0, 0.004),
            style_reveal: SmoothValue::new(1.0, 20.0, 0.004),
            agy_5h: SmoothValue::new(0.0, 12.0, 0.15),
            agy_7d: SmoothValue::new(0.0, 12.0, 0.15),
            cdx_5h: SmoothValue::new(0.0, 12.0, 0.15),
            cdx_7d: SmoothValue::new(0.0, 12.0, 0.15),
            cld_5h: SmoothValue::new(0.0, 12.0, 0.15),
            cld_7d: SmoothValue::new(0.0, 12.0, 0.15),
            initialized_quota: false,
            last_tick: Instant::now(),
        }
    }

    pub fn set_quota_targets(&mut self, snap: &AiQuotaSnapshot) {
        let a5 = snap.antigravity_5h.map_or(0.0, |q| q.remaining_pct.clamp(0.0, 100.0));
        let a7 = snap.antigravity_7d.map_or(0.0, |q| q.remaining_pct.clamp(0.0, 100.0));
        let c5 = snap.codex_5h.map_or(0.0, |q| q.remaining_pct.clamp(0.0, 100.0));
        let c7 = snap.codex_7d.map_or(0.0, |q| q.remaining_pct.clamp(0.0, 100.0));
        let l5 = snap.claude_5h.map_or(0.0, |q| q.remaining_pct.clamp(0.0, 100.0));
        let l7 = snap.claude_7d.map_or(0.0, |q| q.remaining_pct.clamp(0.0, 100.0));

        if !self.initialized_quota
            && (snap.antigravity_5h.is_some()
                || snap.codex_5h.is_some()
                || snap.claude_5h.is_some())
        {
            // Animate smoothly from ~78% of target on first real load (never from 0 abruptly).
            self.agy_5h.snap(a5 * 0.78);
            self.agy_7d.snap(a7 * 0.78);
            self.cdx_5h.snap(c5 * 0.78);
            self.cdx_7d.snap(c7 * 0.78);
            self.cld_5h.snap(l5 * 0.78);
            self.cld_7d.snap(l7 * 0.78);
            self.initialized_quota = true;
        }

        self.agy_5h.set_target(a5);
        self.agy_7d.set_target(a7);
        self.cdx_5h.set_target(c5);
        self.cdx_7d.set_target(c7);
        self.cld_5h.set_target(l5);
        self.cld_7d.set_target(l7);
        self.last_tick = Instant::now();
    }

    pub fn trigger_style_switch(&mut self) {
        self.style_reveal.snap(0.0);
        self.style_reveal.set_target(1.0);
        self.last_tick = Instant::now();
    }

    pub fn set_hovered(&mut self, hovered: bool) {
        self.hover.set_target(if hovered { 1.0 } else { 0.0 });
        self.last_tick = Instant::now();
    }

    pub fn set_pressed(&mut self, pressed: bool) {
        self.press.set_target(if pressed { 1.0 } else { 0.0 });
        self.last_tick = Instant::now();
    }

    pub fn is_animating(&self) -> bool {
        self.hover.is_active()
            || self.press.is_active()
            || self.style_reveal.is_active()
            || self.agy_5h.is_active()
            || self.agy_7d.is_active()
            || self.cdx_5h.is_active()
            || self.cdx_7d.is_active()
            || self.cld_5h.is_active()
            || self.cld_7d.is_active()
    }

    /// Advances all smooth values. Returns true if any animation is still running.
    pub fn tick(&mut self) -> bool {
        let now = Instant::now();
        let dt = now.duration_since(self.last_tick).as_secs_f32();
        self.last_tick = now;

        let mut active = false;
        active |= self.hover.step(dt);
        active |= self.press.step(dt);
        active |= self.style_reveal.step(dt);
        active |= self.agy_5h.step(dt);
        active |= self.agy_7d.step(dt);
        active |= self.cdx_5h.step(dt);
        active |= self.cdx_7d.step(dt);
        active |= self.cld_5h.step(dt);
        active |= self.cld_7d.step(dt);
        active
    }

    /// Press feedback scale (`1.0` at rest -> `0.97` when pressed).
    #[inline]
    pub fn press_scale(&self) -> f32 {
        1.0 - 0.03 * self.press.current
    }
}
