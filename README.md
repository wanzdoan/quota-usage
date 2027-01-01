# Quota Usage

Ultra-lightweight native Windows 11/10 taskbar monitor written in **100% pure Rust** (Win32 + pure-CPU SDF antialiasing + GDI 2x supersampled text — no Electron, no Direct2D/DirectWrite, no COM). Displays **Antigravity (Gemini 5h / 7d)** and **Codex (5h / 7d)** remaining quotas as circular progress rings directly on the **left side of the Windows taskbar** with a 100% transparent background.

## Features
- **Ultra-low footprint**: ~600 KB single `.exe`, ~2.3 MB private RAM (~0.1 MB working set), `0.0%` idle CPU.
- **Native Windows 11 taskbar feel**:
  - 100% transparent background at rest (blends seamlessly with Mica/Acrylic Light & Dark taskbars).
  - Crisp circular progress rings with rounded caps, showing `5h` / `%` and `7d` / `%` centered inside each ring.
  - Automatic low-quota warnings: amber (`<= 20%`) and red (`<= 10%`).
  - Per-Monitor V2 DPI-aware (`100%`–`200%` scaling).
- **Safe, 100% local quota collection (zero direct remote API calls, zero OAuth token access)**:
  - **Antigravity (Desktop & CLI)**: discovers live local daemons from `%USERPROFILE%\.gemini\antigravity*\daemon\*.json` (`hub_*.json` & `cli_*.json`), verifies PID + executable name (`language_server.exe` / `agy.exe`), and queries loopback `http://127.0.0.1:<httpPort>/exa.language_server_pb.LanguageServerService/RetrieveUserQuotaSummary` with `{"forceRefresh":false}` (polled every 180s, 30s manual refresh cooldown, `GetUserStatus` fallback).
  - **Codex**: reads local session JSONL files from `$CODEX_HOME/sessions` (or `%USERPROFILE%\.codex\sessions`), scanning only the tail 64–512 KiB of the newest files, cached by `(auth.json mtime, file sizes)` — zero network traffic.
- **Controls (Right-click on the widget or System Tray icon)**:
  - `Refresh Now (safe cache)`
  - `Show Antigravity (5h / 7d)` / `Show Codex (5h / 7d)`
  - `Move Left (-16 px)` / `Move Right (+16 px)` / `Reset Position` (saved in `%APPDATA%\Quota Usage\config.json`)
  - `Start with Windows` (`HKCU\Software\Microsoft\Windows\CurrentVersion\Run\QuotaUsage`)
  - `Exit`

## Build from Source

Requires Rust toolchain (`cargo`) on Windows:

```powershell
cargo test
cargo build --release
```

Output binary: `target\release\quota-usage.exe` (can be renamed to `Quota Usage.exe`).

## CLI Mode

```powershell
# Print current quotas to stdout (debug build or console-attached)
quota-usage.exe --cli
quota-usage.exe --json
```

## License

MIT
