# Quota Usage

Ultra-lightweight native Windows 11/10 taskbar monitor written in **100% pure Rust** (Win32 + pure-CPU SDF rendering + 2x supersampled GDI text). Displays **Antigravity (Gemini)**, **Codex**, and **Claude Code** `5h` / `7d` remaining quotas directly on the **left side of the Windows taskbar** with a transparent background and smooth animations.

<p align="center">
  <img src="assets/screenshots/styles.png" alt="5 Taskbar Display Styles" width="700" />
</p>

<p align="center">
  <img src="assets/screenshots/settings-popover.png" alt="Modern Native Settings Popover" width="440" />
</p>

## Highlights

- **Ultra-low footprint**: ~660 KB single `.exe`, ~2–3 MB private RAM, `0.0%` idle CPU (animations run only during transitions and stop completely once settled).
- **5 Taskbar Styles**: `Rings`, `Bars`, `Pills`, `Arcs`, and `Segments` — switch live with smooth easing and automatic Light/Dark Windows 11 theme + Per-Monitor V2 DPI support.
- **Native Settings Popover**: Left-click the taskbar widget (or tray icon) for live reset countdowns, visual style picker, provider toggles, position offset, and Start with Windows.
- **100% Local & Account-Safe** *(zero direct remote API calls, zero OAuth token access)*:
  - **Antigravity (Desktop & CLI)**: Queries the local loopback daemon (`127.0.0.1` via `%USERPROFILE%\.gemini\antigravity*\daemon\*.json`) with `{"forceRefresh":false}`.
  - **Codex**: Reads local session tail logs from `$CODEX_HOME/sessions` (or `%USERPROFILE%\.codex\sessions`).
  - **Claude Code**: Reads `cachedUsageUtilization` from `%USERPROFILE%\.claude.json` (or `$CLAUDE_CONFIG_DIR\.claude.json`), cached by file mtime & size.

## Download

Grab the latest `Quota Usage.exe` from [Releases](https://github.com/wanzdoan/quota-usage/releases/latest) and run it — no installer or runtime dependencies required.

## Build from Source

```powershell
cargo test
cargo build --release
```

CLI mode:

```powershell
quota-usage.exe --cli
quota-usage.exe --json
```

## License

MIT
