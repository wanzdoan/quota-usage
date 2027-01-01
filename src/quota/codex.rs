//! Safe 100% local Codex quota reader (adapted from fursonek/smooth).
//! Reads `$CODEX_HOME/sessions/YYYY/MM/DD/*.jsonl` tail 512 KiB, zero network.

use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde_json::Value;

use super::{QuotaWindow, clamp_secs, parse_timestamp, user_home};

const CODEX_FAST_TAIL_BYTES: u64 = 64 * 1024;
const CODEX_MAX_TAIL_BYTES: u64 = 512 * 1024;

#[derive(Default)]
pub struct CodexFileCache {
    seen_key: Option<(Option<i64>, Vec<(PathBuf, u64)>)>,
    plan: Option<CodexPlan>,
}

#[derive(Debug, Clone, PartialEq)]
struct CodexPlan {
    primary: Option<QuotaWindow>,
    secondary: Option<QuotaWindow>,
    seen: i64,
}

fn codex_home() -> Option<PathBuf> {
    std::env::var_os("CODEX_HOME")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .or_else(|| Some(user_home()?.join(".codex")))
}

fn file_mtime_secs(path: &Path) -> Option<i64> {
    let secs = fs::metadata(path)
        .ok()?
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_secs();
    Some(secs as i64)
}

fn newest_children(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .collect();
    v.sort();
    v.reverse();
    v
}

pub fn poll(cache: &mut CodexFileCache, now: i64) -> (Option<QuotaWindow>, Option<QuotaWindow>) {
    let Some(home) = codex_home() else {
        return (None, None);
    };
    let sessions_root = home.join("sessions");
    if !sessions_root.is_dir() {
        return (None, None);
    }
    let signed_in = file_mtime_secs(&home.join("auth.json"));

    let days = newest_children(&sessions_root)
        .into_iter()
        .take(2)
        .flat_map(|y| newest_children(&y).into_iter().take(2))
        .flat_map(|m| newest_children(&m).into_iter().take(4));
    let mut files: Vec<(i64, PathBuf)> = days
        .take(6)
        .flat_map(|d| newest_children(&d))
        .filter(|f| f.extension().and_then(|e| e.to_str()) == Some("jsonl"))
        .filter_map(|f| Some((file_mtime_secs(&f)?, f)))
        .collect();
    files.sort_by_key(|(t, _)| std::cmp::Reverse(*t));
    files.truncate(12);

    let key = (
        signed_in,
        files
            .iter()
            .map(|(_, f)| (f.clone(), fs::metadata(f).map_or(0, |m| m.len())))
            .collect::<Vec<_>>(),
    );

    if cache.seen_key.as_ref() != Some(&key) {
        let plan = newest_plan(&files, signed_in, |p| read_tail(p));
        cache.seen_key = Some(key);
        cache.plan = plan;
    }

    match &cache.plan {
        Some(plan) => (
            plan.primary.map(|w| refresh_if_reset(w, now)),
            plan.secondary.map(|w| refresh_if_reset(w, now)),
        ),
        None => (None, None),
    }
}

fn refresh_if_reset(w: QuotaWindow, now: i64) -> QuotaWindow {
    if w.resets_at > 0 && now >= w.resets_at {
        QuotaWindow {
            remaining_pct: 100.0,
            resets_at: w.resets_at,
        }
    } else {
        w
    }
}

fn read_tail(path: &Path) -> Option<Vec<u8>> {
    let mut file = fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    // Fast path: read only the last 64 KiB first; expand to 512 KiB only if rate_limits not found.
    let fast_start = len.saturating_sub(CODEX_FAST_TAIL_BYTES);
    file.seek(SeekFrom::Start(fast_start)).ok()?;
    let mut buf = Vec::new();
    file.by_ref()
        .take(CODEX_FAST_TAIL_BYTES)
        .read_to_end(&mut buf)
        .ok()?;
    if fast_start == 0 || buf.windows(11).any(|w| w == b"rate_limits") {
        return Some(buf);
    }
    buf.clear();
    file.seek(SeekFrom::Start(len.saturating_sub(CODEX_MAX_TAIL_BYTES)))
        .ok()?;
    file.take(CODEX_MAX_TAIL_BYTES).read_to_end(&mut buf).ok()?;
    Some(buf)
}

fn newest_plan<T>(
    files: &[(i64, T)],
    signed_in: Option<i64>,
    read: impl Fn(&T) -> Option<Vec<u8>>,
) -> Option<CodexPlan> {
    let mut best: Option<CodexPlan> = None;
    for (at, file) in files {
        let Some(bytes) = read(file) else { continue };
        let fallback = if signed_in.is_some() { 0 } else { *at };
        let Some(plan) = parse_jsonl(&String::from_utf8_lossy(&bytes), fallback) else {
            continue;
        };
        if signed_in.is_some_and(|t| plan.seen <= t) {
            continue;
        }
        if best.as_ref().is_none_or(|p| p.seen < plan.seen) {
            best = Some(plan);
        }
    }
    best
}

fn parse_jsonl(jsonl: &str, fallback_seen: i64) -> Option<CodexPlan> {
    jsonl
        .lines()
        .rev()
        .filter(|l| l.contains("rate_limits"))
        .find_map(|line| {
            let v: Value = serde_json::from_str(line).ok()?;
            if v.get("type").is_some_and(|t| t != "event_msg")
                || v.pointer("/payload/type").is_some_and(|t| t != "token_count")
            {
                return None;
            }
            let limits = v
                .pointer("/payload/rate_limits")
                .or_else(|| v.get("rate_limits"))?;
            if limits
                .get("limit_id")
                .and_then(Value::as_str)
                .is_some_and(|id| !id.is_empty() && id != "codex")
            {
                return None;
            }
            let seen = v
                .get("timestamp")
                .and_then(parse_timestamp)
                .unwrap_or(fallback_seen);

            let parse_win = |key: &str| -> Option<QuotaWindow> {
                let w = limits.get(key).filter(|w| w.is_object())?;
                let used = json_num(w, &["used_percent", "usedPercent"])?;
                let resets_at = json_num(w, &["resets_at", "resetsAt", "reset_at"])
                    .map(|n| clamp_secs(if n > 1e11 { n / 1000.0 } else { n }))
                    .or_else(|| json_num(w, &["resets_in_seconds"]).map(|s| seen + clamp_secs(s)))
                    .unwrap_or(0);
                Some(QuotaWindow {
                    remaining_pct: (100.0 - used as f32).clamp(0.0, 100.0),
                    resets_at,
                })
            };

            let primary = parse_win("primary");
            let secondary = parse_win("secondary");
            (primary.is_some() || secondary.is_some()).then_some(CodexPlan {
                primary,
                secondary,
                seen,
            })
        })
}

fn json_num(v: &Value, keys: &[&str]) -> Option<f64> {
    keys.iter()
        .find_map(|k| v.get(*k))
        .and_then(|x| x.as_f64().or_else(|| x.as_str()?.parse().ok()))
        .filter(|n| n.is_finite())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_primary_and_secondary_windows_and_ignores_non_codex_limit_id() {
        let jsonl = concat!(
            r#"{"type":"event_msg","timestamp":"2027-01-01T00:10:00Z","payload":{"type":"token_count","rate_limits":{"limit_id":"codex","primary":{"used_percent":20.0,"resets_at":1798783200},"secondary":{"used_percent":65.0,"resets_at":1799366400}}}}"#,
            "\n",
            r#"{"type":"event_msg","timestamp":"2027-01-01T00:12:00Z","payload":{"type":"token_count","rate_limits":{"limit_id":"gpt-5-mini","primary":{"used_percent":99.0}}}}"#,
            "\n"
        );
        let plan = parse_jsonl(jsonl, 0).unwrap();
        assert!((plan.primary.unwrap().remaining_pct - 80.0).abs() < 0.01);
        assert!((plan.secondary.unwrap().remaining_pct - 35.0).abs() < 0.01);
    }
}
