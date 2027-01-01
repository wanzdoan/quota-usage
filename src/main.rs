#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod config;
mod quota;
mod taskbar;

use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};
use windows::core::w;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--cli" || a == "--json") {
        let snap = quota::read_once();
        if args.iter().any(|a| a == "--json") {
            println!(
                "{}",
                serde_json::to_string_pretty(&snap).unwrap_or_else(|_| "{}".into())
            );
        } else {
            let now = quota::unix_now();
            let fmt = |label: &str, w: Option<quota::QuotaWindow>| match w {
                Some(q) => {
                    let cd = quota::format_countdown(q.resets_at, now);
                    if cd.is_empty() {
                        format!("{label:<8} {:5.1}%", q.remaining_pct)
                    } else {
                        format!("{label:<8} {:5.1}%  (reset in {cd})", q.remaining_pct)
                    }
                }
                None => format!("{label:<8}    --"),
            };
            println!("{}", fmt("AGY 5h", snap.antigravity_5h));
            println!("{}", fmt("AGY 7d", snap.antigravity_7d));
            println!("{}", fmt("CDX 5h", snap.codex_5h));
            println!("{}", fmt("CDX 7d", snap.codex_7d));
            println!("{}", fmt("CLD 5h", snap.claude_5h));
            println!("{}", fmt("CLD 7d", snap.claude_7d));
        }
        return;
    }

    // Single-instance guard.
    let _mutex = unsafe { CreateMutexW(None, false, w!("Local\\QuotaUsage_SingleInstance")) };
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        return;
    }

    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    if let Err(err) = taskbar::window::run() {
        eprintln!("quota-usage error: {err:?}");
    }
}
