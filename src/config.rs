//! Persistent configuration for `ai-quota-bar` stored at `%APPDATA%\ai-quota-bar\config.json`.

use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DisplayStyle {
    /// Circular progress rings with 5h/% and 7d/% inside each ring.
    #[default]
    Rings,
    /// Stacked horizontal progress bars with 5h % and 7d % on each bar.
    Bars,
    /// Sleek capsule pills with micro-progress underline.
    Pills,
    /// Open 240-degree speedometer gauge arcs.
    Arcs,
    /// Segmented LED telemetry blocks with crisp % readouts.
    Segments,
}

impl DisplayStyle {
    pub const ALL: [Self; 5] = [
        Self::Rings,
        Self::Bars,
        Self::Pills,
        Self::Arcs,
        Self::Segments,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Rings => "Rings",
            Self::Bars => "Bars",
            Self::Pills => "Pills",
            Self::Arcs => "Arcs",
            Self::Segments => "Segments",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AppConfig {
    /// Additional horizontal offset from the left anchor on the taskbar (logical px, 96 DPI).
    pub left_offset_px: i32,
    /// Show Antigravity (Gemini) 5h & 7d quotas.
    pub show_antigravity: bool,
    /// Show Codex 5h & 7d quotas.
    pub show_codex: bool,
    /// Show Claude (Claude Code) 5h & 7d quotas.
    pub show_claude: bool,
    /// Active visual display style on the taskbar.
    pub display_style: DisplayStyle,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            left_offset_px: 0,
            show_antigravity: true,
            show_codex: true,
            show_claude: true,
            display_style: DisplayStyle::Rings,
        }
    }
}

impl AppConfig {
    pub fn path() -> Option<PathBuf> {
        let appdata = std::env::var_os("APPDATA")?;
        Some(PathBuf::from(appdata).join("Quota Usage").join("config.json"))
    }

    pub fn load() -> Self {
        let Some(path) = Self::path() else {
            return Self::default();
        };
        if let Ok(text) = fs::read_to_string(&path) {
            return serde_json::from_str(&text).unwrap_or_default();
        }
        // Migrate legacy config if present.
        if let Some(appdata) = std::env::var_os("APPDATA") {
            let legacy = PathBuf::from(appdata).join("ai-quota-bar").join("config.json");
            if let Ok(text) = fs::read_to_string(&legacy) {
                if let Ok(cfg) = serde_json::from_str::<Self>(&text) {
                    cfg.save();
                    return cfg;
                }
            }
        }
        Self::default()
    }

    pub fn save(&self) {
        let Some(path) = Self::path() else { return };
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(json) = serde_json::to_string_pretty(self) {
            let _ = fs::write(&path, json);
        }
    }
}

/// Checks whether auto-start registry entry `HKCU\...\Run\AIQuotaBar` exists.
#[cfg(windows)]
pub fn is_autostart_enabled() -> bool {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, KEY_READ, RegCloseKey, RegOpenKeyExW, RegQueryValueExW};
    use windows::core::w;

    let mut hkey = windows::Win32::System::Registry::HKEY::default();
    let ok = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Run"),
            Some(0),
            KEY_READ,
            &mut hkey,
        )
    }
    .is_ok();
    if !ok {
        return false;
    }
    let exists = unsafe { RegQueryValueExW(hkey, w!("QuotaUsage"), None, None, None, None) }.is_ok();
    let _ = unsafe { RegCloseKey(hkey) };
    exists
}

/// Enables or disables auto-start via `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\AIQuotaBar`.
#[cfg(windows)]
pub fn set_autostart(enable: bool) -> bool {
    use windows::Win32::System::Registry::{
        HKEY_CURRENT_USER, KEY_WRITE, REG_SZ, RegCloseKey, RegDeleteValueW, RegOpenKeyExW,
        RegSetValueExW,
    };
    use windows::core::w;

    let mut hkey = windows::Win32::System::Registry::HKEY::default();
    let ok = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Run"),
            Some(0),
            KEY_WRITE,
            &mut hkey,
        )
    }
    .is_ok();
    if !ok {
        return false;
    }
    let result = if enable {
        let Some(exe) = std::env::current_exe().ok() else {
            let _ = unsafe { RegCloseKey(hkey) };
            return false;
        };
        let cmd = format!("\"{}\"", exe.display());
        let wide: Vec<u16> = cmd.encode_utf16().chain(std::iter::once(0)).collect();
        let bytes = unsafe {
            std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2)
        };
        let _ = unsafe { RegDeleteValueW(hkey, w!("AIQuotaBar")) };
        unsafe { RegSetValueExW(hkey, w!("QuotaUsage"), Some(0), REG_SZ, Some(bytes)) }.is_ok()
    } else {
        let _ = unsafe { RegDeleteValueW(hkey, w!("AIQuotaBar")) };
        unsafe { RegDeleteValueW(hkey, w!("QuotaUsage")) }.is_ok()
    };
    let _ = unsafe { RegCloseKey(hkey) };
    result
}
