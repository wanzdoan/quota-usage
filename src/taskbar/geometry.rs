//! Windows taskbar discovery, DPI, theme, and left-side placement geometry.

use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Gdi::{GetWindowRgnBox, RGN_ERROR};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, REG_VALUE_TYPE, RegCloseKey, RegOpenKeyExW,
    RegQueryValueExW,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, GetWindowRect};
use windows::core::{PCWSTR, w};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TaskbarMetrics {
    pub host: HWND,
    /// Full `Shell_TrayWnd` rect in screen pixels.
    pub bar_rect: RECT,
    /// Visible rect clipped by `GetWindowRgnBox` (important at 150%/200% Win11 scaling).
    pub visible_rect: RECT,
    /// DPI scale factor (1.0 at 96 DPI).
    pub scale: f32,
    /// True if Windows taskbar uses light theme.
    pub light_theme: bool,
    /// True if Windows 11 taskbar icons are centered (`TaskbarAl == 1`).
    pub centered: bool,
    /// True if Windows 11 Widgets button is shown on the left (`TaskbarDa != 0`).
    pub widgets_visible: bool,
}

impl TaskbarMetrics {
    /// Reads the current primary taskbar (`Shell_TrayWnd`) geometry and shell settings.
    pub fn read() -> Option<Self> {
        let host = unsafe { FindWindowW(w!("Shell_TrayWnd"), PCWSTR::null()) }.ok()?;
        if host.0.is_null() {
            return None;
        }
        let mut bar_rect = RECT::default();
        unsafe { GetWindowRect(host, &mut bar_rect) }.ok()?;
        if bar_rect.right <= bar_rect.left || bar_rect.bottom <= bar_rect.top {
            return None;
        }

        let visible_rect = clipped_visible_rect(host, bar_rect);
        let dpi = unsafe { GetDpiForWindow(host) };
        let scale = if dpi >= 96 { dpi as f32 / 96.0 } else { 1.0 };

        let light_theme = read_hkcu_dword(
            w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
            w!("SystemUsesLightTheme"),
        )
        .is_some_and(|v| v != 0);

        let centered = read_hkcu_dword(
            w!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced"),
            w!("TaskbarAl"),
        )
        .is_none_or(|v| v != 0);

        let widgets_visible = read_hkcu_dword(
            w!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced"),
            w!("TaskbarDa"),
        )
        .is_some_and(|v| v != 0);

        Some(Self {
            host,
            bar_rect,
            visible_rect,
            scale,
            light_theme,
            centered,
            widgets_visible,
        })
    }

    /// Computes child-window placement `(x, y, width, height)` in `Shell_TrayWnd`
    /// client pixels, anchored on the **left** side of the taskbar.
    pub fn left_placement(&self, desired_width_px: i32, left_offset_logical: i32) -> (i32, i32, i32, i32) {
        let vis_top_rel = (self.visible_rect.top - self.bar_rect.top).max(0);
        let vis_left_rel = (self.visible_rect.left - self.bar_rect.left).max(0);
        let vis_height = (self.visible_rect.bottom - self.visible_rect.top).max(24);
        let vis_width = (self.visible_rect.right - self.visible_rect.left).max(desired_width_px);

        // Leave space for the Windows 11 Widgets button on the far left when centered + widgets on.
        let base_left_logical = if self.centered && self.widgets_visible {
            168.0
        } else {
            10.0
        };
        let x = vis_left_rel
            + ((base_left_logical + left_offset_logical as f32) * self.scale).round() as i32;
        let max_x = (vis_left_rel + vis_width - desired_width_px).max(vis_left_rel);
        let x = x.clamp(vis_left_rel, max_x);

        let pad_y = 1;
        let h = (vis_height - pad_y * 2).max(32);
        let y = vis_top_rel + (vis_height - h) / 2;

        (x, y, desired_width_px, h)
    }
}

fn clipped_visible_rect(hwnd: HWND, rect: RECT) -> RECT {
    let mut rgn = RECT::default();
    let kind = unsafe { GetWindowRgnBox(hwnd, &mut rgn) };
    if kind == RGN_ERROR || rgn.right <= rgn.left || rgn.bottom <= rgn.top {
        return rect;
    }
    RECT {
        left: rect.left.max(rect.left + rgn.left),
        top: rect.top.max(rect.top + rgn.top),
        right: rect.right.min(rect.left + rgn.right),
        bottom: rect.bottom.min(rect.top + rgn.bottom),
    }
}

fn read_hkcu_dword(subkey: PCWSTR, value_name: PCWSTR) -> Option<u32> {
    let mut hkey = HKEY::default();
    unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, subkey, Some(0), KEY_READ, &mut hkey) }
        .ok()
        .ok()?;
    let mut data: u32 = 0;
    let mut len = std::mem::size_of::<u32>() as u32;
    let mut kind = REG_VALUE_TYPE::default();
    let ok = unsafe {
        RegQueryValueExW(
            hkey,
            value_name,
            None,
            Some(&mut kind),
            Some(&mut data as *mut u32 as *mut u8),
            Some(&mut len),
        )
    }
    .is_ok();
    let _ = unsafe { RegCloseKey(hkey) };
    ok.then_some(data)
}
