//! Safe local AI quota polling for Antigravity (Gemini), Codex, and Claude Code (5h/7d).

pub mod antigravity;
pub mod claude;
pub mod codex;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;

const ANTIGRAVITY_POLL_INTERVAL: Duration = Duration::from_secs(180);
const ANTIGRAVITY_MANUAL_COOLDOWN: Duration = Duration::from_secs(30);
const CODEX_POLL_INTERVAL: Duration = Duration::from_secs(30);
pub(crate) const DAY_SECS: i64 = 86_400;

/// One quota window's remaining percentage and optional reset timestamp.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct QuotaWindow {
    /// Remaining quota percentage, 0.0..=100.0.
    pub remaining_pct: f32,
    /// Reset timestamp in Unix seconds; 0 if unknown.
    pub resets_at: i64,
}

/// Latest local AI quota snapshot.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AiQuotaSnapshot {
    pub antigravity_5h: Option<QuotaWindow>,
    pub antigravity_7d: Option<QuotaWindow>,
    pub codex_5h: Option<QuotaWindow>,
    pub codex_7d: Option<QuotaWindow>,
    pub claude_5h: Option<QuotaWindow>,
    pub claude_7d: Option<QuotaWindow>,
    pub agy_source: Option<String>,
    pub updated_at: i64,
}

/// Background poller with manual wake support and strict safety cooldowns.
pub struct QuotaPoller {
    latest: Arc<Mutex<AiQuotaSnapshot>>,
    wake: Arc<(Mutex<bool>, Condvar)>,
    stop: Arc<AtomicBool>,
}

impl QuotaPoller {
    pub fn start(on_update: impl Fn() + Send + 'static) -> Self {
        let latest = Arc::new(Mutex::new(AiQuotaSnapshot::default()));
        let wake = Arc::new((Mutex::new(false), Condvar::new()));
        let stop = Arc::new(AtomicBool::new(false));

        let shared_latest = Arc::clone(&latest);
        let shared_wake = Arc::clone(&wake);
        let shared_stop = Arc::clone(&stop);

        let _ = std::thread::Builder::new()
            .name("ai-quota-poller".into())
            .spawn(move || {
                let mut last_agy: Option<Instant> = None;
                let mut codex_cache = codex::CodexFileCache::default();
                let mut claude_cache = claude::ClaudeFileCache::default();

                while !shared_stop.load(Ordering::Relaxed) {
                    let manual = {
                        let mut flag = shared_wake.0.lock().unwrap();
                        std::mem::replace(&mut *flag, false)
                    };

                    let now = unix_now();
                    let min_interval = if manual {
                        ANTIGRAVITY_MANUAL_COOLDOWN
                    } else {
                        ANTIGRAVITY_POLL_INTERVAL
                    };
                    let should_poll_agy = last_agy.is_none_or(|t| t.elapsed() >= min_interval);

                    let agy_res = if should_poll_agy {
                        last_agy = Some(Instant::now());
                        Some(antigravity::poll(now))
                    } else {
                        None
                    };

                    let (codex_5h, codex_7d) = codex::poll(&mut codex_cache, now);
                    let (claude_5h, claude_7d) = claude::poll(&mut claude_cache, now);

                    let mut changed = false;
                    if let Ok(mut guard) = shared_latest.lock() {
                        let prev = guard.clone();
                        if let Some(res) = agy_res {
                            if res.w5h.is_some() || res.w7d.is_some() {
                                guard.antigravity_5h = res.w5h;
                                guard.antigravity_7d = res.w7d;
                                guard.agy_source = res.source;
                            }
                        }
                        guard.codex_5h = codex_5h;
                        guard.codex_7d = codex_7d;
                        guard.claude_5h = claude_5h;
                        guard.claude_7d = claude_7d;
                        if guard.antigravity_5h != prev.antigravity_5h
                            || guard.antigravity_7d != prev.antigravity_7d
                            || guard.codex_5h != prev.codex_5h
                            || guard.codex_7d != prev.codex_7d
                            || guard.claude_5h != prev.claude_5h
                            || guard.claude_7d != prev.claude_7d
                        {
                            guard.updated_at = now;
                            changed = true;
                        }
                    }

                    if changed {
                        on_update();
                    }

                    let (lock, cvar) = &*shared_wake;
                    let guard = lock.lock().unwrap();
                    if !*guard && !shared_stop.load(Ordering::Relaxed) {
                        let _ = cvar.wait_timeout(guard, CODEX_POLL_INTERVAL);
                    }
                }
            });

        Self { latest, wake, stop }
    }

    pub fn snapshot(&self) -> AiQuotaSnapshot {
        self.latest
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    /// Wakes the poller for a safe `forceRefresh: false` refresh (respecting 30s cooldown).
    pub fn request_refresh(&self) {
        let (lock, cvar) = &*self.wake;
        if let Ok(mut flag) = lock.lock() {
            *flag = true;
            cvar.notify_all();
        }
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
        let (lock, cvar) = &*self.wake;
        if let Ok(mut flag) = lock.lock() {
            *flag = true;
            cvar.notify_all();
        }
    }
}

/// One-shot synchronous read (used by `--cli` mode).
pub fn read_once() -> AiQuotaSnapshot {
    let now = unix_now();
    let agy = antigravity::poll(now);
    let mut cache = codex::CodexFileCache::default();
    let (codex_5h, codex_7d) = codex::poll(&mut cache, now);
    let mut claude_cache = claude::ClaudeFileCache::default();
    let (claude_5h, claude_7d) = claude::poll(&mut claude_cache, now);
    AiQuotaSnapshot {
        antigravity_5h: agy.w5h,
        antigravity_7d: agy.w7d,
        codex_5h,
        codex_7d,
        claude_5h,
        claude_7d,
        agy_source: agy.source,
        updated_at: now,
    }
}

pub fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

pub(crate) fn user_home() -> Option<std::path::PathBuf> {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from)
}

pub(crate) fn clamp_secs(n: f64) -> i64 {
    n.clamp(0.0, 1e11) as i64
}

pub(crate) fn parse_timestamp(v: &Value) -> Option<i64> {
    if let Some(n) = v.as_f64() {
        return Some(clamp_secs(if n > 1e11 { n / 1000.0 } else { n }));
    }
    let s = v.as_str()?;
    let year: i64 = s.get(0..4)?.parse().ok()?;
    let month: i64 = s.get(5..7)?.parse().ok()?;
    let day: i64 = s.get(8..10)?.parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let days = days_from_civil(year, month, day);
    let mut t = days * DAY_SECS;
    if s.len() >= 16 {
        let hour: i64 = s.get(11..13)?.parse().ok()?;
        let min: i64 = s.get(14..16)?.parse().ok()?;
        let sec: i64 = if s.as_bytes().get(16) == Some(&b':') {
            s.get(17..19)?.parse().ok()?
        } else {
            0
        };
        t += hour * 3600 + min * 60 + sec;
    }
    if s.len() > 19 {
        let tail = &s[s.len() - 6..];
        if (tail.starts_with('+') || tail.starts_with('-')) && tail.as_bytes()[3] == b':' {
            let oh: i64 = tail.get(1..3)?.parse().ok()?;
            let om: i64 = tail.get(4..6)?.parse().ok()?;
            let offset = oh * 3600 + om * 60;
            t -= if tail.starts_with('-') { -offset } else { offset };
        }
    }
    Some(t)
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = year - i64::from(month <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m = month + if month > 2 { -3 } else { 9 };
    let doy = (153 * m + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Formats remaining time until `resets_at` (e.g. `3h 12m` or `4d 6h`).
pub fn format_countdown(resets_at: i64, now: i64) -> String {
    if resets_at <= 0 {
        return String::new();
    }
    let left = resets_at - now;
    if left <= 0 {
        return "ready".into();
    }
    let days = left / DAY_SECS;
    let hours = (left % DAY_SECS) / 3600;
    let mins = (left % 3600) / 60;
    if days > 0 {
        format!("{days}d {hours}h")
    } else if hours > 0 {
        format!("{hours}h {mins}m")
    } else {
        format!("{mins}m")
    }
}
