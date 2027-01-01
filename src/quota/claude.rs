//! Safe 100% local Claude Code quota reader (zero network, zero OAuth token usage).
//! Reads `cachedUsageUtilization` persisted by Claude Code in `%USERPROFILE%\.claude.json`
//! (or `$CLAUDE_CONFIG_DIR\.claude.json`), cached by `(mtime, file_len)` for near-zero idle CPU.

use std::fs;
use std::path::PathBuf;
use std::time::SystemTime;

use serde_json::Value;

use crate::quota::{QuotaWindow, parse_timestamp, user_home};

#[derive(Default)]
pub struct ClaudeFileCache {
    last_key: Option<(Option<SystemTime>, u64)>,
    raw_5h: Option<QuotaWindow>,
    raw_7d: Option<QuotaWindow>,
}

/// Polls local Claude Code quota cache. Returns `(5h, 7d)` windows if available.
pub fn poll(cache: &mut ClaudeFileCache, now: i64) -> (Option<QuotaWindow>, Option<QuotaWindow>) {
    let Some(path) = claude_json_path() else {
        return (None, None);
    };
    let Ok(meta) = fs::metadata(&path) else {
        cache.last_key = None;
        cache.raw_5h = None;
        cache.raw_7d = None;
        return (None, None);
    };

    let key = (meta.modified().ok(), meta.len());
    if cache.last_key.as_ref() != Some(&key) {
        if let Ok(text) = fs::read_to_string(&path) {
            let (w5h, w7d) = parse_claude_json(&text);
            cache.raw_5h = w5h;
            cache.raw_7d = w7d;
            cache.last_key = Some(key);
        }
    }

    (
        apply_reset_expiry(cache.raw_5h, now),
        apply_reset_expiry(cache.raw_7d, now),
    )
}

fn claude_json_path() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("CLAUDE_CONFIG_DIR").filter(|v| !v.is_empty()) {
        let p = PathBuf::from(dir).join(".claude.json");
        if p.exists() {
            return Some(p);
        }
    }
    let home = user_home()?;
    Some(home.join(".claude.json"))
}

fn apply_reset_expiry(win: Option<QuotaWindow>, now: i64) -> Option<QuotaWindow> {
    win.map(|mut q| {
        if q.resets_at > 0 && q.resets_at <= now {
            q.remaining_pct = 100.0;
        }
        q
    })
}

fn parse_window_obj(obj: &Value, precise_key: &str, pct_key: &str) -> Option<QuotaWindow> {
    let used = obj
        .get(precise_key)
        .and_then(Value::as_f64)
        .or_else(|| obj.get(pct_key).and_then(Value::as_f64))? as f32;
    let remaining_pct = (100.0 - used).clamp(0.0, 100.0);
    let resets_at = obj.get("resets_at").and_then(parse_timestamp).unwrap_or(0);
    Some(QuotaWindow {
        remaining_pct,
        resets_at,
    })
}

pub(crate) fn parse_claude_json(text: &str) -> (Option<QuotaWindow>, Option<QuotaWindow>) {
    let Ok(root) = serde_json::from_str::<Value>(text) else {
        return (None, None);
    };
    let Some(util) = root
        .get("cachedUsageUtilization")
        .and_then(|v| v.get("utilization"))
    else {
        return (None, None);
    };

    let mut w5h = util
        .get("five_hour")
        .and_then(|v| parse_window_obj(v, "utilization_precise", "utilization"));
    let mut w7d = util
        .get("seven_day")
        .and_then(|v| parse_window_obj(v, "utilization_precise", "utilization"));

    // Fallback to `limits` array if primary fields are missing.
    if (w5h.is_none() || w7d.is_none())
        && let Some(limits) = util.get("limits").and_then(Value::as_array)
    {
        for item in limits {
            let kind = item.get("kind").and_then(Value::as_str).unwrap_or("");
            let group = item.get("group").and_then(Value::as_str).unwrap_or("");
            if w5h.is_none() && (kind == "session" || group == "session") {
                w5h = parse_window_obj(item, "percent_precise", "percent");
            } else if w7d.is_none() && (kind == "weekly_all" || group == "weekly") {
                w7d = parse_window_obj(item, "percent_precise", "percent");
            }
        }
    }

    (w5h, w7d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_five_hour_and_seven_day_utilization() {
        let sample = r#"{
            "cachedUsageUtilization": {
                "fetchedAtMs": 1798784933685,
                "utilization": {
                    "five_hour": {
                        "utilization": 2,
                        "utilization_precise": 1.5,
                        "resets_at": "2027-01-01T11:20:00+00:00"
                    },
                    "seven_day": {
                        "utilization": 14,
                        "utilization_precise": 14.2,
                        "resets_at": "2027-01-02T13:00:00+00:00"
                    }
                }
            }
        }"#;
        let (w5h, w7d) = parse_claude_json(sample);
        let w5h = w5h.expect("5h");
        let w7d = w7d.expect("7d");
        assert!((w5h.remaining_pct - 98.5).abs() < 0.01);
        assert!((w7d.remaining_pct - 85.8).abs() < 0.01);
        assert!(w5h.resets_at > 0);
        assert!(w7d.resets_at > w5h.resets_at);

        // Expired window automatically resets to 100% remaining.
        let expired = apply_reset_expiry(Some(w5h), w5h.resets_at + 10).unwrap();
        assert!((expired.remaining_pct - 100.0).abs() < 0.01);
    }

    #[test]
    fn falls_back_to_limits_array() {
        let sample = r#"{
            "cachedUsageUtilization": {
                "utilization": {
                    "limits": [
                        { "kind": "session", "group": "session", "percent_precise": 25.0, "resets_at": "2027-01-01T11:20:00+00:00" },
                        { "kind": "weekly_all", "group": "weekly", "percent": 10, "resets_at": "2027-01-02T13:00:00+00:00" }
                    ]
                }
            }
        }"#;
        let (w5h, w7d) = parse_claude_json(sample);
        assert!((w5h.unwrap().remaining_pct - 75.0).abs() < 0.01);
        assert!((w7d.unwrap().remaining_pct - 90.0).abs() < 0.01);
    }
}
