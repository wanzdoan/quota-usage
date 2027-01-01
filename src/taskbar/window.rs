//! Layered child window hosted inside Windows `Shell_TrayWnd` (left side),
//! plus a lightweight system tray icon and right-click context menu.

use std::cell::RefCell;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::{TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent};
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
    Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, PCWSTR, w};

use crate::config::{self, AppConfig};
use crate::quota::{AiQuotaSnapshot, QuotaPoller, format_countdown, unix_now};
use crate::taskbar::geometry::TaskbarMetrics;
use crate::taskbar::render::Renderer;

pub const WM_QUOTA_UPDATED: u32 = WM_APP + 10;
const WM_TRAY_ICON: u32 = WM_APP + 11;

const TIMER_CHECK: usize = 1;
const CHECK_INTERVAL_MS: u32 = 5000;
const TRAY_ICON_ID: u32 = 1;

const IDM_REFRESH: usize = 1001;
const IDM_TOGGLE_AGY: usize = 1002;
const IDM_TOGGLE_CDX: usize = 1003;
const IDM_OFFSET_LEFT: usize = 1004;
const IDM_OFFSET_RIGHT: usize = 1005;
const IDM_OFFSET_RESET: usize = 1006;
const IDM_AUTOSTART: usize = 1007;
const IDM_EXIT: usize = 1099;

struct AppState {
    hwnd: HWND,
    host: HWND,
    renderer: Renderer,
    poller: QuotaPoller,
    cfg: AppConfig,
    metrics: TaskbarMetrics,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    hovered: bool,
    tracking_mouse: bool,
    taskbar_created_msg: u32,
    tray_added: bool,
    tray_icon: HICON,
    last_tip: String,
}

thread_local! {
    static STATE: RefCell<Option<AppState>> = const { RefCell::new(None) };
}

/// Runs the native Win32 taskbar widget message loop until the user exits.
pub fn run() -> windows::core::Result<()> {
    let hinstance = unsafe { GetModuleHandleW(None) }.inspect_err(|e| eprintln!("GetModuleHandleW failed: {e:?}"))?;
    let class_name = w!("AIQuotaBarTaskbarWidget");

    let app_icon = unsafe {
        LoadImageW(
            Some(hinstance.into()),
            PCWSTR(1 as *const u16),
            IMAGE_ICON,
            0,
            0,
            LR_DEFAULTSIZE,
        )
    }
    .ok()
    .map(|h| HICON(h.0))
    .unwrap_or_else(|| unsafe { LoadIconW(None, IDI_APPLICATION) }.unwrap_or_default());

    let wc = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(wnd_proc),
        hInstance: hinstance.into(),
        hIcon: app_icon,
        hIconSm: app_icon,
        hCursor: unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default(),
        lpszClassName: class_name,
        ..Default::default()
    };
    unsafe { RegisterClassExW(&wc) };

    let metrics = loop {
        if let Some(m) = TaskbarMetrics::read() {
            break m;
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    };

    let cfg = AppConfig::load();
    let renderer = Renderer::new().inspect_err(|e| eprintln!("Renderer::new failed: {e:?}"))?;
    let desired_w = renderer.desired_width_px(&cfg, metrics.scale);
    let (x, y, w, h) = metrics.left_placement(desired_w, cfg.left_offset_px);

    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_LAYERED | WS_EX_NOPARENTNOTIFY,
            class_name,
            w!("Quota Usage"),
            WS_CHILD | WS_CLIPSIBLINGS,
            x,
            y,
            w,
            h,
            Some(metrics.host),
            None,
            Some(hinstance.into()),
            None,
        )
    }
    .inspect_err(|e| eprintln!("CreateWindowExW failed: {e:?} (host={:?}, x={x}, y={y}, w={w}, h={h})", metrics.host))?;

    detach_input_from_parent(metrics.host);

    let hwnd_raw = hwnd.0 as isize;
    let poller = QuotaPoller::start(move || {
        let target = HWND(hwnd_raw as *mut core::ffi::c_void);
        let _ = unsafe { PostMessageW(Some(target), WM_QUOTA_UPDATED, WPARAM(0), LPARAM(0)) };
    });

    let taskbar_created_msg = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };

    let tray_icon = unsafe {
        LoadImageW(
            Some(hinstance.into()),
            PCWSTR(1 as *const u16),
            IMAGE_ICON,
            16,
            16,
            LR_DEFAULTCOLOR,
        )
    }
    .ok()
    .map(|h| HICON(h.0))
    .unwrap_or(app_icon);

    let mut state = AppState {
        hwnd,
        host: metrics.host,
        renderer,
        poller,
        cfg,
        metrics,
        x,
        y,
        width: w,
        height: h,
        hovered: false,
        tracking_mouse: false,
        taskbar_created_msg,
        tray_added: false,
        tray_icon,
        last_tip: String::new(),
    };

    add_or_update_tray(&mut state, false);
    repaint_state(&state);
    let _ = unsafe {
        SetWindowPos(
            hwnd,
            Some(HWND_TOP),
            x,
            y,
            w,
            h,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        )
    };
    trim_working_set();
    unsafe {
        let _ = SetTimer(Some(hwnd), TIMER_CHECK, CHECK_INTERVAL_MS, None);
    }

    STATE.with(|cell| *cell.borrow_mut() = Some(state));

    let mut msg = MSG::default();
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    STATE.with(|cell| {
        if let Some(mut st) = cell.borrow_mut().take() {
            st.poller.stop();
            remove_tray(&mut st);
            if !st.tray_icon.0.is_null() {
                let _ = unsafe { DestroyIcon(st.tray_icon) };
            }
        }
    });

    Ok(())
}

fn detach_input_from_parent(parent: HWND) {
    let cur_tid = unsafe { GetCurrentThreadId() };
    let parent_tid = unsafe { GetWindowThreadProcessId(parent, None) };
    if parent_tid != 0 && parent_tid != cur_tid {
        let _ = unsafe { AttachThreadInput(cur_tid, parent_tid, false) };
    }
}

fn repaint_state(st: &AppState) {
    let snap = st.poller.snapshot();
    let _ = st.renderer.paint(
        st.hwnd,
        st.width,
        st.height,
        st.metrics.scale,
        st.metrics.light_theme,
        st.hovered,
        &st.cfg,
        &snap,
    );
}

fn trim_working_set() {
    use windows::Win32::System::ProcessStatus::K32EmptyWorkingSet;
    use windows::Win32::System::Threading::GetCurrentProcess;
    unsafe {
        let _ = K32EmptyWorkingSet(GetCurrentProcess());
    }
}

fn sync_geometry(st: &mut AppState) {
    let Some(next) = TaskbarMetrics::read() else {
        return;
    };

    let host_changed = next.host != st.host;
    if host_changed {
        let _ = unsafe { SetParent(st.hwnd, Some(next.host)) };
        detach_input_from_parent(next.host);
        st.host = next.host;
    }

    let desired_w = st.renderer.desired_width_px(&st.cfg, next.scale);
    let (x, y, w, h) = next.left_placement(desired_w, st.cfg.left_offset_px);
    let pos_changed = host_changed || x != st.x || y != st.y || w != st.width || h != st.height;
    let visual_changed = next.scale != st.metrics.scale
        || next.light_theme != st.metrics.light_theme
        || w != st.width
        || h != st.height;

    st.metrics = next;
    st.x = x;
    st.y = y;
    st.width = w;
    st.height = h;

    if pos_changed {
        let _ = unsafe {
            SetWindowPos(
                st.hwnd,
                Some(HWND_TOP),
                x,
                y,
                w,
                h,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            )
        };
    }
    if visual_changed {
        repaint_state(st);
    }
}

fn format_tooltip(snap: &AiQuotaSnapshot) -> String {
    let now = unix_now();
    let fmt_line = |name: &str, w: Option<crate::quota::QuotaWindow>| match w {
        Some(q) => {
            let cd = format_countdown(q.resets_at, now);
            if cd.is_empty() {
                format!("{name}: {:.0}%", q.remaining_pct.round())
            } else {
                format!("{name}: {:.0}% ({cd})", q.remaining_pct.round())
            }
        }
        None => format!("{name}: --"),
    };
    format!(
        "Quota Usage\n{}\n{}\n{}\n{}",
        fmt_line("AGY 5h", snap.antigravity_5h),
        fmt_line("AGY 7d", snap.antigravity_7d),
        fmt_line("CDX 5h", snap.codex_5h),
        fmt_line("CDX 7d", snap.codex_7d),
    )
}

fn add_or_update_tray(st: &mut AppState, modify_only: bool) {
    let snap = st.poller.snapshot();
    let tip = format_tooltip(&snap);
    if modify_only && st.tray_added && tip == st.last_tip {
        return;
    }

    let mut nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: st.hwnd,
        uID: TRAY_ICON_ID,
        uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
        uCallbackMessage: WM_TRAY_ICON,
        hIcon: st.tray_icon,
        ..Default::default()
    };
    let wide: Vec<u16> = tip.encode_utf16().take(127).collect();
    for (dst, &src) in nid.szTip.iter_mut().zip(wide.iter()) {
        *dst = src;
    }

    if !st.tray_added && !modify_only {
        st.tray_added = unsafe { Shell_NotifyIconW(NIM_ADD, &nid) }.as_bool();
        if st.tray_added {
            st.last_tip = tip;
        }
    } else if st.tray_added {
        if unsafe { Shell_NotifyIconW(NIM_MODIFY, &nid) }.as_bool() {
            st.last_tip = tip;
        }
    }
}

fn remove_tray(st: &mut AppState) {
    if st.tray_added {
        let nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: st.hwnd,
            uID: TRAY_ICON_ID,
            ..Default::default()
        };
        let _ = unsafe { Shell_NotifyIconW(NIM_DELETE, &nid) };
        st.tray_added = false;
    }
}

fn show_context_menu(st: &AppState) {
    let Ok(menu) = (unsafe { CreatePopupMenu() }) else {
        return;
    };
    let append = |id: usize, text: &str, checked: bool| {
        let flags = MF_STRING | if checked { MF_CHECKED } else { MF_UNCHECKED };
        let wide = HSTRING::from(text);
        let _ = unsafe { AppendMenuW(menu, flags, id, PCWSTR(wide.as_ptr())) };
    };

    append(IDM_REFRESH, "Refresh Now (safe cache)", false);
    let _ = unsafe { AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null()) };
    append(IDM_TOGGLE_AGY, "Show Antigravity (5h / 7d)", st.cfg.show_antigravity);
    append(IDM_TOGGLE_CDX, "Show Codex (5h / 7d)", st.cfg.show_codex);
    let _ = unsafe { AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null()) };
    append(IDM_OFFSET_LEFT, "Move Left (-16 px)", false);
    append(IDM_OFFSET_RIGHT, "Move Right (+16 px)", false);
    append(
        IDM_OFFSET_RESET,
        &format!("Reset Position (offset: {} px)", st.cfg.left_offset_px),
        false,
    );
    let _ = unsafe { AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null()) };
    append(IDM_AUTOSTART, "Start with Windows", config::is_autostart_enabled());
    let _ = unsafe { AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null()) };
    append(IDM_EXIT, "Exit", false);

    let mut pt = POINT::default();
    let _ = unsafe { GetCursorPos(&mut pt) };
    let _ = unsafe { SetForegroundWindow(st.hwnd) };
    let _ = unsafe {
        TrackPopupMenu(
            menu,
            TPM_LEFTALIGN | TPM_BOTTOMALIGN | TPM_RIGHTBUTTON,
            pt.x,
            pt.y,
            Some(0),
            st.hwnd,
            None,
        )
    };
    let _ = unsafe { PostMessageW(Some(st.hwnd), WM_NULL, WPARAM(0), LPARAM(0)) };
    let _ = unsafe { DestroyMenu(menu) };
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let handled = STATE.with(|cell| {
        let Ok(mut borrow) = cell.try_borrow_mut() else {
            return None;
        };
        let Some(st) = borrow.as_mut() else {
            return None;
        };

        if msg == st.taskbar_created_msg && st.taskbar_created_msg != 0 {
            st.tray_added = false;
            sync_geometry(st);
            add_or_update_tray(st, false);
            return Some(LRESULT(0));
        }

        match msg {
            WM_TIMER if wparam.0 == TIMER_CHECK => {
                sync_geometry(st);
                Some(LRESULT(0))
            }
            WM_SETTINGCHANGE | WM_DISPLAYCHANGE => {
                sync_geometry(st);
                Some(LRESULT(0))
            }
            WM_QUOTA_UPDATED => {
                repaint_state(st);
                add_or_update_tray(st, true);
                trim_working_set();
                Some(LRESULT(0))
            }
            WM_MOUSEMOVE => {
                if !st.tracking_mouse {
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    if unsafe { TrackMouseEvent(&mut tme) }.is_ok() {
                        st.tracking_mouse = true;
                    }
                }
                if !st.hovered {
                    st.hovered = true;
                    repaint_state(st);
                }
                Some(LRESULT(0))
            }
            WM_MOUSELEAVE => {
                st.tracking_mouse = false;
                if st.hovered {
                    st.hovered = false;
                    repaint_state(st);
                }
                Some(LRESULT(0))
            }
            WM_RBUTTONUP | WM_CONTEXTMENU => {
                show_context_menu(st);
                Some(LRESULT(0))
            }
            WM_LBUTTONUP => {
                st.poller.request_refresh();
                Some(LRESULT(0))
            }
            WM_TRAY_ICON => {
                let ev = (lparam.0 & 0xffff) as u32;
                if ev == WM_RBUTTONUP || ev == WM_CONTEXTMENU || ev == WM_LBUTTONUP {
                    show_context_menu(st);
                }
                Some(LRESULT(0))
            }
            WM_COMMAND => {
                let cmd = wparam.0 & 0xffff;
                match cmd {
                    IDM_REFRESH => {
                        st.poller.request_refresh();
                    }
                    IDM_TOGGLE_AGY => {
                        if st.cfg.show_codex || !st.cfg.show_antigravity {
                            st.cfg.show_antigravity = !st.cfg.show_antigravity;
                            st.cfg.save();
                            sync_geometry(st);
                            repaint_state(st);
                        }
                    }
                    IDM_TOGGLE_CDX => {
                        if st.cfg.show_antigravity || !st.cfg.show_codex {
                            st.cfg.show_codex = !st.cfg.show_codex;
                            st.cfg.save();
                            sync_geometry(st);
                            repaint_state(st);
                        }
                    }
                    IDM_OFFSET_LEFT => {
                        st.cfg.left_offset_px = (st.cfg.left_offset_px - 16).clamp(-400, 2000);
                        st.cfg.save();
                        sync_geometry(st);
                    }
                    IDM_OFFSET_RIGHT => {
                        st.cfg.left_offset_px = (st.cfg.left_offset_px + 16).clamp(-400, 2000);
                        st.cfg.save();
                        sync_geometry(st);
                    }
                    IDM_OFFSET_RESET => {
                        st.cfg.left_offset_px = 0;
                        st.cfg.save();
                        sync_geometry(st);
                    }
                    IDM_AUTOSTART => {
                        let enable = !config::is_autostart_enabled();
                        let _ = config::set_autostart(enable);
                    }
                    IDM_EXIT => {
                        let _ = unsafe { DestroyWindow(hwnd) };
                    }
                    _ => {}
                }
                Some(LRESULT(0))
            }
            WM_DESTROY => {
                let _ = unsafe { KillTimer(Some(hwnd), TIMER_CHECK) };
                unsafe { PostQuitMessage(0) };
                Some(LRESULT(0))
            }
            _ => None,
        }
    });

    handled.unwrap_or_else(|| unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) })
}
