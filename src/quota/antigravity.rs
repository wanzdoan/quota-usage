//! Safe local Antigravity (Desktop & CLI) quota reader via loopback `RetrieveUserQuotaSummary`.

use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::time::{Duration, UNIX_EPOCH};

use serde_json::Value;

use super::{QuotaWindow, parse_timestamp, user_home};

const RPC_QUOTA_SUMMARY: &str =
    "/exa.language_server_pb.LanguageServerService/RetrieveUserQuotaSummary";
const RPC_USER_STATUS: &str = "/exa.language_server_pb.LanguageServerService/GetUserStatus";
const LOOPBACK_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_HTTP_RESPONSE_BYTES: usize = 2 * 1024 * 1024;

#[derive(Debug, Clone, Default)]
pub struct AntigravityResult {
    pub w5h: Option<QuotaWindow>,
    pub w7d: Option<QuotaWindow>,
    pub source: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct DaemonInfo {
    source: String,
    pid: u32,
    http_port: u16,
    csrf_token: String,
    mtime: u64,
}

#[cfg(windows)]
fn is_antigravity_pid_alive(pid: u32) -> bool {
    use windows::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
    use windows::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
        QueryFullProcessImageNameW,
    };
    use windows::core::PWSTR;

    if pid == 0 {
        return false;
    }
    let Ok(handle) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }) else {
        return false;
    };
    let mut alive = false;
    let mut exit_code: u32 = 0;
    if unsafe { GetExitCodeProcess(handle, &mut exit_code) }.is_ok()
        && exit_code == STILL_ACTIVE.0 as u32
    {
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        if unsafe {
            QueryFullProcessImageNameW(
                handle,
                PROCESS_NAME_WIN32,
                PWSTR(buf.as_mut_ptr()),
                &mut len,
            )
        }
        .is_ok()
        {
            let path = String::from_utf16_lossy(&buf[..len as usize]);
            if let Some(name) = Path::new(&path).file_name().and_then(|n| n.to_str()) {
                let lower = name.to_ascii_lowercase();
                alive = lower == "language_server.exe" || lower == "agy.exe";
            }
        }
    }
    let _ = unsafe { CloseHandle(handle) };
    alive
}

#[cfg(not(windows))]
fn is_antigravity_pid_alive(pid: u32) -> bool {
    pid > 0
}

fn discover_daemons(gemini_root: &Path, pid_alive: impl Fn(u32) -> bool) -> Vec<DaemonInfo> {
    let Ok(entries) = fs::read_dir(gemini_root) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if !name_str.to_ascii_lowercase().starts_with("antigravity") {
            continue;
        }
        let daemon_dir = entry.path().join("daemon");
        let Ok(files) = fs::read_dir(&daemon_dir) else {
            continue;
        };
        for f in files.flatten() {
            let path = f.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let Ok(meta) = f.metadata() else { continue };
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_secs());
            let Ok(text) = fs::read_to_string(&path) else {
                continue;
            };
            let Ok(v) = serde_json::from_str::<Value>(&text) else {
                continue;
            };
            let Some(pid) = v
                .get("pid")
                .and_then(Value::as_u64)
                .and_then(|p| u32::try_from(p).ok())
            else {
                continue;
            };
            let Some(http_port) = v
                .get("httpPort")
                .and_then(Value::as_u64)
                .filter(|&p| p > 0 && p <= 65535)
                .map(|p| p as u16)
            else {
                continue;
            };
            let Some(csrf) = v
                .get("csrfToken")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            if !pid_alive(pid) {
                continue;
            }
            let source = v
                .get("subclientType")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(|s| s.to_ascii_lowercase())
                .unwrap_or_else(|| {
                    if path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.starts_with("cli_"))
                    {
                        "cli".into()
                    } else {
                        "hub".into()
                    }
                });
            found.push(DaemonInfo {
                source,
                pid,
                http_port,
                csrf_token: csrf.to_owned(),
                mtime,
            });
        }
    }
    found.sort_by_key(|d| std::cmp::Reverse(d.mtime));
    found
}

fn post_loopback_json(
    port: u16,
    path: &str,
    csrf_token: &str,
    body: &str,
) -> Option<(u16, String)> {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream = TcpStream::connect_timeout(&addr, LOOPBACK_TIMEOUT).ok()?;
    let _ = stream.set_read_timeout(Some(LOOPBACK_TIMEOUT));
    let _ = stream.set_write_timeout(Some(LOOPBACK_TIMEOUT));

    let req = format!(
        "POST {path} HTTP/1.1\r\n\
         Host: 127.0.0.1:{port}\r\n\
         Content-Type: application/json\r\n\
         Connect-Protocol-Version: 1\r\n\
         x-codeium-csrf-token: {csrf_token}\r\n\
         Content-Length: {}\r\n\
         Connection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(req.as_bytes()).ok()?;

    let mut raw = Vec::new();
    let _ = stream.take(MAX_HTTP_RESPONSE_BYTES as u64).read_to_end(&mut raw);
    let header_end = raw.windows(4).position(|w| w == b"\r\n\r\n")?;
    let header_str = String::from_utf8_lossy(&raw[..header_end]);
    let status = header_str
        .lines()
        .next()?
        .split_whitespace()
        .nth(1)?
        .parse::<u16>()
        .ok()?;
    let is_chunked = header_str.lines().any(|l| {
        let low = l.to_ascii_lowercase();
        low.starts_with("transfer-encoding:") && low.contains("chunked")
    });
    let body_bytes = &raw[header_end + 4..];
    let decoded = if is_chunked {
        decode_chunked(body_bytes)?
    } else {
        body_bytes.to_vec()
    };
    Some((status, String::from_utf8_lossy(&decoded).into_owned()))
}

fn decode_chunked(mut input: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let crlf = input.windows(2).position(|w| w == b"\r\n")?;
        let size_str = std::str::from_utf8(&input[..crlf]).ok()?.trim();
        let size_hex = size_str.split(';').next()?.trim();
        let size = usize::from_str_radix(size_hex, 16).ok()?;
        input = &input[crlf + 2..];
        if size == 0 {
            break;
        }
        if input.len() < size {
            return None;
        }
        out.extend_from_slice(&input[..size]);
        input = &input[size..];
        if input.starts_with(b"\r\n") {
            input = &input[2..];
        }
    }
    Some(out)
}

pub fn poll(now: i64) -> AntigravityResult {
    let Some(home) = user_home() else {
        return AntigravityResult::default();
    };
    let daemons = discover_daemons(&home.join(".gemini"), is_antigravity_pid_alive);
    for daemon in daemons {
        if let Some((status, body)) = post_loopback_json(
            daemon.http_port,
            RPC_QUOTA_SUMMARY,
            &daemon.csrf_token,
            r#"{"forceRefresh":false}"#,
        ) {
            if status == 200 {
                let (w5h, w7d) = parse_quota_summary(&body, now);
                if w5h.is_some() || w7d.is_some() {
                    return AntigravityResult {
                        w5h,
                        w7d,
                        source: Some(daemon.source),
                    };
                }
            } else if matches!(status, 404 | 405 | 501)
                && let Some((200, fb_body)) =
                    post_loopback_json(daemon.http_port, RPC_USER_STATUS, &daemon.csrf_token, "{}")
            {
                let (w5h, w7d) = parse_user_status(&fb_body, now);
                if w5h.is_some() || w7d.is_some() {
                    return AntigravityResult {
                        w5h,
                        w7d,
                        source: Some(daemon.source),
                    };
                }
            }
        }
    }
    AntigravityResult::default()
}

pub fn parse_quota_summary(json: &str, now: i64) -> (Option<QuotaWindow>, Option<QuotaWindow>) {
    let Ok(root) = serde_json::from_str::<Value>(json) else {
        return (None, None);
    };
    let inner = root.get("response").filter(|v| v.is_object()).unwrap_or(&root);

    let mut entries: Vec<(String, &Value)> = Vec::new();
    if let Some(groups) = inner.get("groups").and_then(Value::as_array) {
        for g in groups {
            let gname = g
                .get("displayName")
                .or_else(|| g.get("description"))
                .and_then(Value::as_str)
                .unwrap_or_default();
            if let Some(buckets) = g.get("buckets").and_then(Value::as_array) {
                for b in buckets {
                    entries.push((gname.to_owned(), b));
                }
            }
        }
    }
    if let Some(buckets) = inner.get("buckets").and_then(Value::as_array) {
        for b in buckets {
            entries.push((String::new(), b));
        }
    }

    let gemini_entries: Vec<&(String, &Value)> = entries
        .iter()
        .filter(|(g, b)| {
            let hay = format!(
                "{} {} {} {}",
                g,
                b.get("bucketId").and_then(Value::as_str).unwrap_or_default(),
                b.get("displayName")
                    .and_then(Value::as_str)
                    .unwrap_or_default(),
                b.get("description")
                    .and_then(Value::as_str)
                    .unwrap_or_default(),
            )
            .to_ascii_lowercase();
            hay.contains("gemini") || hay.contains("flash") || hay.contains("pro")
        })
        .collect();
    let pool: Vec<&(String, &Value)> = if gemini_entries.is_empty() {
        entries.iter().collect()
    } else {
        gemini_entries
    };

    let mut w5h: Option<QuotaWindow> = None;
    let mut w7d: Option<QuotaWindow> = None;

    for (_, b) in pool {
        if b.get("disabled").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        let Some(frac) = b.get("remainingFraction").and_then(Value::as_f64) else {
            continue;
        };
        if !frac.is_finite() {
            continue;
        }
        let resets_at = b.get("resetTime").and_then(parse_timestamp).unwrap_or(0);
        let pct = if resets_at > 0 && now >= resets_at {
            100.0
        } else {
            (frac * 100.0).clamp(0.0, 100.0) as f32
        };
        let win = QuotaWindow {
            remaining_pct: pct,
            resets_at,
        };

        let label = format!(
            "{} {} {}",
            b.get("window").and_then(Value::as_str).unwrap_or_default(),
            b.get("refreshWindowLabel")
                .and_then(Value::as_str)
                .unwrap_or_default(),
            b.get("bucketId").and_then(Value::as_str).unwrap_or_default(),
        )
        .to_ascii_lowercase();

        let is_7d = label.contains("7d")
            || label.contains("7 day")
            || label.contains("7-day")
            || label.contains("week");
        let is_5h = label.contains("5h")
            || label.contains("5 hour")
            || label.contains("5-hour")
            || label.contains("session")
            || label.contains("short");

        if is_7d {
            w7d = pick_lower(w7d, win);
        } else if is_5h {
            w5h = pick_lower(w5h, win);
        } else if resets_at > 0 && now > 0 {
            if resets_at - now > 12 * 3600 {
                w7d = pick_lower(w7d, win);
            } else {
                w5h = pick_lower(w5h, win);
            }
        } else if w5h.is_none() {
            w5h = Some(win);
        } else if w7d.is_none() {
            w7d = Some(win);
        }
    }

    (w5h, w7d)
}

pub fn parse_user_status(json: &str, now: i64) -> (Option<QuotaWindow>, Option<QuotaWindow>) {
    let Ok(root) = serde_json::from_str::<Value>(json) else {
        return (None, None);
    };
    let Some(configs) = root
        .pointer("/userStatus/cascadeModelConfigData/clientModelConfigs")
        .and_then(Value::as_array)
    else {
        return (None, None);
    };
    let mut best: Option<QuotaWindow> = None;
    for cfg in configs {
        let label = cfg
            .get("label")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_ascii_lowercase();
        if !label.is_empty() && !label.contains("gemini") {
            continue;
        }
        let Some(q) = cfg.get("quotaInfo") else {
            continue;
        };
        let Some(frac) = q.get("remainingFraction").and_then(Value::as_f64) else {
            continue;
        };
        if !frac.is_finite() {
            continue;
        }
        let resets_at = q.get("resetTime").and_then(parse_timestamp).unwrap_or(0);
        let pct = if resets_at > 0 && now >= resets_at {
            100.0
        } else {
            (frac * 100.0).clamp(0.0, 100.0) as f32
        };
        best = pick_lower(
            best,
            QuotaWindow {
                remaining_pct: pct,
                resets_at,
            },
        );
    }
    (best, None)
}

fn pick_lower(cur: Option<QuotaWindow>, next: QuotaWindow) -> Option<QuotaWindow> {
    match cur {
        Some(prev) if prev.remaining_pct <= next.remaining_pct => Some(prev),
        _ => Some(next),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn parses_5h_and_7d_gemini_buckets() {
        let json = r#"{
            "response": {
                "groups": [{
                    "displayName": "Gemini",
                    "buckets": [
                        {"bucketId":"gemini_5h","window":"5h","remainingFraction":0.81,"resetTime":"2027-01-01T05:00:00Z"},
                        {"bucketId":"gemini_7d","window":"7d","remainingFraction":0.33,"resetTime":"2027-01-07T00:00:00Z"}
                    ]
                }]
            }
        }"#;
        let now = parse_timestamp(&Value::String("2027-01-01T01:00:00Z".into())).unwrap();
        let (w5h, w7d) = parse_quota_summary(json, now);
        assert!((w5h.unwrap().remaining_pct - 81.0).abs() < 0.01);
        assert!((w7d.unwrap().remaining_pct - 33.0).abs() < 0.01);
    }

    #[test]
    fn loopback_post_enforces_force_refresh_false_and_decodes_chunked() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let t = std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let mut buf = [0u8; 2048];
            let n = sock.read(&mut buf).unwrap();
            let req = String::from_utf8_lossy(&buf[..n]).into_owned();
            assert!(req.contains("x-codeium-csrf-token: csrf-abc"));
            assert!(req.contains(r#"{"forceRefresh":false}"#));
            let body = r#"{"response":{"buckets":[]}}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{}\r\n0\r\n\r\n",
                body.len(),
                body
            );
            sock.write_all(resp.as_bytes()).unwrap();
        });
        let (code, body) =
            post_loopback_json(port, RPC_QUOTA_SUMMARY, "csrf-abc", r#"{"forceRefresh":false}"#)
                .unwrap();
        t.join().unwrap();
        assert_eq!(code, 200);
        assert_eq!(body, r#"{"response":{"buckets":[]}}"#);
    }
}
