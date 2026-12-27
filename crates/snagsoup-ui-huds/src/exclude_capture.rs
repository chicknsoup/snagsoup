//! Win32 `SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE)` wrapper so SnagSoup HUD
//! windows (Recording HUD, Countdown, Panoramic HUD) remain visible to the user but are
//! automatically excluded from screen captures and recorded MP4s.

use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use snagsoup_win_platform::dpi::PhysicalRect;
use std::mem::size_of;
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::{GetLastError, HWND, POINT, RECT};
use windows_sys::Win32::Graphics::Dwm::{
    DWMWA_TRANSITIONS_FORCEDISABLED, DwmFlush, DwmSetWindowAttribute,
};
use windows_sys::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
};
use windows_sys::Win32::System::Threading::{
    AttachThreadInput, GetCurrentProcessId, GetCurrentThreadId,
};
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_MOVE, MOUSEINPUT, SendInput, SetFocus,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, FindWindowW, GWL_EXSTYLE, GWL_STYLE, GetClassNameW, GetCursorPos,
    GetForegroundWindow, GetWindowDisplayAffinity, GetWindowLongW, GetWindowRect,
    GetWindowThreadProcessId, HWND_NOTOPMOST, HWND_TOP, HWND_TOPMOST, IsIconic, IsWindow,
    IsWindowVisible, IsZoomed, PostMessageW, SW_HIDE, SW_RESTORE, SW_SHOW, SW_SHOWNOACTIVATE,
    SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW,
    SetForegroundWindow, SetWindowDisplayAffinity, SetWindowLongW, SetWindowPos, ShowWindow,
    WA_INACTIVE, WM_ACTIVATE, WM_CANCELMODE, WS_BORDER, WS_CAPTION, WS_DLGFRAME,
    WS_EX_DLGMODALFRAME, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_WINDOWEDGE,
    WS_POPUP, WS_THICKFRAME,
};

pub const WDA_NONE: u32 = 0x0000_0000;
/// Windows 10 2004+ / Windows 11 flag excluding a top-level window from all screen captures.
pub const WDA_EXCLUDEFROMCAPTURE: u32 = 0x0000_0011;

/// Extract the underlying Win32 `HWND` (as `isize`) from a GPUI [`gpui::Window`].
pub fn extract_hwnd(window: &gpui::Window) -> Option<isize> {
    let handle = HasWindowHandle::window_handle(window).ok()?;
    match handle.as_raw() {
        RawWindowHandle::Win32(win32) => Some(win32.hwnd.get()),
        _ => None,
    }
}

/// Returns `true` for Windows 10/11 immersive shell light-dismiss flyout window classes
/// (`StartMenuExperienceHost.exe`, `SearchHost.exe`, `ShellExperienceHost.exe`, etc.)
/// that sit in `ZBID_IMMERSIVE_*` above `ZBID_DESKTOP` `HWND_TOPMOST` until foreground switches.
pub fn is_immersive_shell_flyout_class(class_name: &str) -> bool {
    matches!(
        class_name,
        "Windows.UI.Core.CoreWindow"
            | "XamlExplorerHostIslandWindow"
            | "Shell_LightDismissOverlay"
            | "LauncherTipWnd"
    )
}

fn hwnd_class_name(hwnd: HWND) -> String {
    if hwnd.is_null() {
        return String::new();
    }
    let mut buf = [0u16; 128];
    let len = unsafe { GetClassNameW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
    if len <= 0 {
        String::new()
    } else {
        String::from_utf16_lossy(&buf[..len as usize])
    }
}

/// Force a full-screen Selection Overlay `HWND` to become the active Foreground Window
/// and trigger native light-dismiss on any open Windows Start Menu / Search / Notification Center
/// flyout *after* `ScreenFreezer` has already captured its pixels into the frozen frame.
///
/// Clears `WS_EX_TOOLWINDOW` and `WS_EX_NOACTIVATE` on the primary overlay `HWND` so Windows
/// Explorer's asynchronous `EVENT_SYSTEM_FOREGROUND` hook recognizes a genuine foreground switch
/// and dismisses `StartMenuExperienceHost` (`ZBID_IMMERSIVE_MOGO`) behind the frozen overlay.
pub fn force_foreground_overlay_hwnd(hwnd: isize) -> bool {
    if hwnd == 0 {
        return false;
    }
    let w = hwnd as HWND;
    unsafe {
        let prev_fg = GetForegroundWindow();

        let prev_is_shell_flyout = !prev_fg.is_null()
            && prev_fg != w
            && IsWindowVisible(prev_fg) != 0
            && is_immersive_shell_flyout_class(&hwnd_class_name(prev_fg));

        // Ensure true borderless `WS_POPUP` (strip `WS_CAPTION | WS_THICKFRAME | WS_BORDER | WS_DLGFRAME`
        // and `WS_EX_WINDOWEDGE | WS_EX_DLGMODALFRAME`) while preserving `WS_EX_TOOLWINDOW` so top
        // AppBars / menubars (e.g. SoupDock, LumaBar) never push the fullscreen overlay below `rcWork.top`.
        // Only temporarily drop `WS_EX_TOOLWINDOW` when `prev_fg` is an immersive Windows Shell flyout
        // (`StartMenuExperienceHost` / `SearchHost`) so Shell light-dismisses it, then restore immediately.
        let cur_style = GetWindowLongW(w, GWL_STYLE) as u32;
        let clean_style =
            (cur_style | WS_POPUP) & !(WS_CAPTION | WS_THICKFRAME | WS_BORDER | WS_DLGFRAME);
        if clean_style != cur_style {
            SetWindowLongW(w, GWL_STYLE, clean_style as i32);
        }
        let cur_ex = GetWindowLongW(w, GWL_EXSTYLE) as u32;
        let mut target_ex =
            (cur_ex | WS_EX_TOPMOST) & !(WS_EX_NOACTIVATE | WS_EX_WINDOWEDGE | WS_EX_DLGMODALFRAME);
        if prev_is_shell_flyout {
            target_ex &= !WS_EX_TOOLWINDOW;
        } else {
            target_ex |= WS_EX_TOOLWINDOW;
        }
        if target_ex != cur_ex {
            SetWindowLongW(w, GWL_EXSTYLE, target_ex as i32);
        }

        let _ = BringWindowToTop(w);
        let _ = SetForegroundWindow(w);

        if GetForegroundWindow() != w {
            let cur_tid = GetCurrentThreadId();
            let fg_tid = if !prev_fg.is_null() {
                GetWindowThreadProcessId(prev_fg, std::ptr::null_mut())
            } else {
                0
            };
            let attached = if fg_tid != 0 && fg_tid != cur_tid {
                AttachThreadInput(cur_tid, fg_tid, 1) != 0
            } else {
                false
            };
            let _ = BringWindowToTop(w);
            let _ = SetForegroundWindow(w);
            let _ = SetFocus(w);
            if attached {
                let _ = AttachThreadInput(cur_tid, fg_tid, 0);
            }
        }

        // Fallback when `prev_fg` is an AppContainer process (e.g. `StartMenuExperienceHost.exe`)
        // or capture was triggered from `WH_KEYBOARD_LL` / delayed timer without foreground token:
        // a zero-delta mouse input grants the calling thread last-input foreground permission.
        if GetForegroundWindow() != w {
            let noop = INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 {
                    mi: MOUSEINPUT {
                        dx: 0,
                        dy: 0,
                        mouseData: 0,
                        dwFlags: MOUSEEVENTF_MOVE,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            };
            let _ = SendInput(1, &noop, size_of::<INPUT>() as i32);
            let _ = BringWindowToTop(w);
            let _ = SetForegroundWindow(w);
            let _ = SetFocus(w);
        }

        // If the previous foreground window was an immersive Shell flyout (`StartMenuExperienceHost`,
        // `SearchHost`, `ShellExperienceHost`), notify it & `Shell_TrayWnd` to cancel flyout mode
        // so it immediately yields `ZBID_IMMERSIVE_*` behind our frozen overlay, then restore
        // `WS_EX_TOOLWINDOW` so AppBars never clamp the overlay.
        if prev_is_shell_flyout {
            let tray_cls: [u16; 14] = [
                b'S' as u16,
                b'h' as u16,
                b'e' as u16,
                b'l' as u16,
                b'l' as u16,
                b'_' as u16,
                b'T' as u16,
                b'r' as u16,
                b'a' as u16,
                b'y' as u16,
                b'W' as u16,
                b'n' as u16,
                b'd' as u16,
                0,
            ];
            let tray_hwnd = FindWindowW(tray_cls.as_ptr(), null());
            if !tray_hwnd.is_null() {
                let _ = PostMessageW(tray_hwnd, WM_CANCELMODE, 0, 0);
            }
            let _ = PostMessageW(prev_fg, WM_CANCELMODE, 0, 0);
            let _ = PostMessageW(prev_fg, WM_ACTIVATE, WA_INACTIVE as usize, w as isize);
            let cur_ex = GetWindowLongW(w, GWL_EXSTYLE) as u32;
            SetWindowLongW(w, GWL_EXSTYLE, (cur_ex | WS_EX_TOOLWINDOW) as i32);
        }

        let _ = SetWindowPos(
            w,
            HWND_TOPMOST,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW | SWP_FRAMECHANGED,
        );
        GetForegroundWindow() == w
    }
}

/// Position and resize a Win32 `HWND` using exact physical screen coordinates `(x, y, w, h)`.
/// Optionally places the window `HWND_TOPMOST` and controls whether it takes foreground focus.
pub fn position_window_physical(
    hwnd: isize,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    topmost: bool,
    activate: bool,
) -> bool {
    if hwnd == 0 {
        return false;
    }
    if topmost {
        unsafe {
            let _ = DwmSetWindowAttribute(
                hwnd as HWND,
                DWMWA_TRANSITIONS_FORCEDISABLED as u32,
                &1u32 as *const _ as *const _,
                size_of::<u32>() as u32,
            );
            // Strip any implicit caption/border styles so the overlay client area matches
            // `(x, y, w, h)` 1:1 with zero non-client inset, and keep `WS_EX_TOOLWINDOW`.
            let cur_style = GetWindowLongW(hwnd as HWND, GWL_STYLE) as u32;
            let clean_style =
                (cur_style | WS_POPUP) & !(WS_CAPTION | WS_THICKFRAME | WS_BORDER | WS_DLGFRAME);
            if clean_style != cur_style {
                SetWindowLongW(hwnd as HWND, GWL_STYLE, clean_style as i32);
            }
            let cur_ex = GetWindowLongW(hwnd as HWND, GWL_EXSTYLE) as u32;
            let clean_ex = (cur_ex | WS_EX_TOPMOST | WS_EX_TOOLWINDOW)
                & !(WS_EX_WINDOWEDGE | WS_EX_DLGMODALFRAME);
            if clean_ex != cur_ex {
                SetWindowLongW(hwnd as HWND, GWL_EXSTYLE, clean_ex as i32);
            }
        }
    }
    let insert_after = if topmost { HWND_TOPMOST } else { HWND_TOP };
    let mut flags = SWP_SHOWWINDOW | SWP_FRAMECHANGED;
    if !activate {
        flags |= SWP_NOACTIVATE;
    }
    let ok = unsafe { SetWindowPos(hwnd as HWND, insert_after, x, y, w.max(1), h.max(1), flags) };
    if topmost && activate {
        let _ = force_foreground_overlay_hwnd(hwnd);
        // Re-assert exact monitor rectangle after foreground switch so no AppBar can shift `y`.
        unsafe {
            let _ = SetWindowPos(
                hwnd as HWND,
                HWND_TOPMOST,
                x,
                y,
                w.max(1),
                h.max(1),
                SWP_SHOWWINDOW | SWP_FRAMECHANGED,
            );
        }
    }
    ok != 0
}

/// Immediately hide a Win32 `HWND` (`SW_HIDE`) with Windows 11 DWM fade-out transitions
/// force-disabled, drop any `HWND_TOPMOST` z-order, and call `DwmFlush()` so DWM composites
/// the clean desktop immediately without any half-faded SnagSoup window or stale Z-order.
pub fn hide_window_hwnd(hwnd: isize) -> bool {
    !hide_windows_batch(&[hwnd]).is_empty()
}

/// Hide multiple Win32 `HWND`s in one pass and execute at most **one** `DwmFlush()` across
/// the entire batch (`0` flushes when none of `hwnds` were visible), returning the subset of
/// `HWND`s that were actually visible and hidden.
pub fn hide_windows_batch(hwnds: &[isize]) -> Vec<isize> {
    let mut hidden = Vec::new();
    unsafe {
        for &hwnd in hwnds {
            if hwnd == 0 || hidden.contains(&hwnd) || IsWindowVisible(hwnd as HWND) == 0 {
                continue;
            }
            let _ = DwmSetWindowAttribute(
                hwnd as HWND,
                DWMWA_TRANSITIONS_FORCEDISABLED as u32,
                &1u32 as *const _ as *const _,
                size_of::<u32>() as u32,
            );
            let _ = SetWindowPos(
                hwnd as HWND,
                HWND_NOTOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
            if ShowWindow(hwnd as HWND, SW_HIDE) != 0 {
                hidden.push(hwnd);
            }
        }
        if !hidden.is_empty() {
            let _ = DwmFlush();
        }
    }
    hidden
}

/// Query whether a Win32 `HWND` is currently visible (`IsWindowVisible != 0`).
pub fn is_window_visible_hwnd(hwnd: isize) -> bool {
    if hwnd == 0 {
        return false;
    }
    unsafe { IsWindowVisible(hwnd as HWND) != 0 }
}

/// Capture the current foreground `HWND` if it belongs to an external application
/// (not this process, visible, and not an immersive Windows Shell flyout).
pub fn capture_external_foreground_hwnd() -> Option<isize> {
    unsafe {
        let fg = GetForegroundWindow();
        if fg.is_null() || IsWindowVisible(fg) == 0 {
            return None;
        }
        let mut pid: u32 = 0;
        GetWindowThreadProcessId(fg, &mut pid);
        if pid == 0 || pid == GetCurrentProcessId() {
            return None;
        }
        if is_immersive_shell_flyout_class(&hwnd_class_name(fg)) {
            return None;
        }
        Some(fg as isize)
    }
}

/// Return foreground focus to a previously captured external `HWND` if it is still valid,
/// visible, and not minimized.
pub fn focus_external_hwnd(hwnd: isize) -> bool {
    if hwnd == 0 {
        return false;
    }
    let w = hwnd as HWND;
    unsafe {
        if IsWindow(w) == 0 || IsWindowVisible(w) == 0 || IsIconic(w) != 0 {
            return false;
        }
        SetForegroundWindow(w) != 0
    }
}

/// Show a hidden Win32 `HWND` without activating or stealing foreground focus, and re-enable
/// normal DWM window transitions.
pub fn show_window_noactivate_hwnd(hwnd: isize) -> bool {
    if hwnd == 0 {
        return false;
    }
    unsafe {
        let _ = ShowWindow(hwnd as HWND, SW_SHOWNOACTIVATE);
        let _ = DwmSetWindowAttribute(
            hwnd as HWND,
            DWMWA_TRANSITIONS_FORCEDISABLED as u32,
            &0u32 as *const _ as *const _,
            size_of::<u32>() as u32,
        );
        true
    }
}

/// Restore (`SW_RESTORE` if minimized, otherwise `SW_SHOW`), raise to `HWND_TOP`, focus a
/// Win32 `HWND`, and re-enable normal DWM window transitions.
pub fn restore_and_focus_hwnd(hwnd: isize) -> bool {
    if hwnd == 0 {
        return false;
    }
    unsafe {
        let cmd = if IsIconic(hwnd as HWND) != 0 {
            SW_RESTORE
        } else {
            SW_SHOW
        };
        let _ = ShowWindow(hwnd as HWND, cmd);
        let _ = SetWindowPos(
            hwnd as HWND,
            HWND_TOP,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
        );
        let focused = SetForegroundWindow(hwnd as HWND) != 0;
        let _ = DwmSetWindowAttribute(
            hwnd as HWND,
            DWMWA_TRANSITIONS_FORCEDISABLED as u32,
            &0u32 as *const _ as *const _,
            size_of::<u32>() as u32,
        );
        focused
    }
}

/// Query `(left, top, width, height, dpi)` of `hwnd` in physical screen pixels via
/// `GetWindowRect` and `GetDpiForWindow`.
pub fn query_hwnd_physical_rect_and_dpi(hwnd: isize) -> Option<(i32, i32, i32, i32, u32)> {
    if hwnd == 0 {
        return None;
    }
    unsafe {
        let mut rc: RECT = std::mem::zeroed();
        if GetWindowRect(hwnd as HWND, &mut rc) == 0 {
            return None;
        }
        let width = rc.right - rc.left;
        let height = rc.bottom - rc.top;
        if width <= 0 || height <= 0 {
            return None;
        }
        let raw_dpi = GetDpiForWindow(hwnd as HWND);
        let dpi = if raw_dpi == 0 { 96 } else { raw_dpi };
        Some((rc.left, rc.top, width, height, dpi))
    }
}

/// Query the current cursor position in virtual-desktop physical screen coordinates.
pub fn get_cursor_physical_pos() -> Option<(i32, i32)> {
    let mut pt = POINT { x: 0, y: 0 };
    let ok = unsafe { GetCursorPos(&mut pt) };
    if ok != 0 { Some((pt.x, pt.y)) } else { None }
}

/// Compute a physical window rectangle of size `(desired_w, desired_h)` clamped to and centered
/// inside `work_area` (excluding taskbar and AppBar docks such as `SoupDock.exe`).
pub fn compute_work_area_centered_rect(
    work_area: PhysicalRect,
    desired_w: i32,
    desired_h: i32,
) -> PhysicalRect {
    let avail_w = work_area.width().max(1);
    let avail_h = work_area.height().max(1);
    let w = desired_w.clamp(1, avail_w);
    let h = desired_h.clamp(1, avail_h);
    let left = work_area.left + (avail_w - w) / 2;
    let top = work_area.top + (avail_h - h) / 2;
    PhysicalRect::new(left, top, left + w, top + h)
}

/// Clamp an existing outer window rectangle `rect` so it fits completely inside `work_area`
/// without overlapping taskbars or AppBar docks.
pub fn clamp_rect_to_work_area(rect: PhysicalRect, work_area: PhysicalRect) -> PhysicalRect {
    let avail_w = work_area.width().max(1);
    let avail_h = work_area.height().max(1);
    let w = rect.width().clamp(1, avail_w);
    let h = rect.height().clamp(1, avail_h);
    let max_left = (work_area.right - w).max(work_area.left);
    let max_top = (work_area.bottom - h).max(work_area.top);
    let left = rect.left.clamp(work_area.left, max_left);
    let top = rect.top.clamp(work_area.top, max_top);
    PhysicalRect::new(left, top, left + w, top + h)
}

/// Ensure a non-maximized, non-minimized Win32 window's full outer rectangle (`GetWindowRect`,
/// including titlebar and borders) sits strictly within its monitor's usable work area
/// (`MONITORINFO.rcWork`, which excludes Windows Taskbar and registered AppBars like `SoupDock.exe`).
pub fn clamp_window_to_work_area(hwnd: isize) -> bool {
    if hwnd == 0 {
        return false;
    }
    let w = hwnd as HWND;
    unsafe {
        if IsWindow(w) == 0 || IsIconic(w) != 0 || IsZoomed(w) != 0 {
            return false;
        }
        let hmon = MonitorFromWindow(w, MONITOR_DEFAULTTONEAREST);
        if hmon.is_null() {
            return false;
        }
        let mut mi: MONITORINFO = std::mem::zeroed();
        mi.cbSize = size_of::<MONITORINFO>() as u32;
        if GetMonitorInfoW(hmon, &mut mi) == 0 {
            return false;
        }
        let mut rc: RECT = std::mem::zeroed();
        if GetWindowRect(w, &mut rc) == 0 {
            return false;
        }
        let cur = PhysicalRect::new(rc.left, rc.top, rc.right, rc.bottom);
        let work = PhysicalRect::new(
            mi.rcWork.left,
            mi.rcWork.top,
            mi.rcWork.right,
            mi.rcWork.bottom,
        );
        let clamped = clamp_rect_to_work_area(cur, work);
        if clamped != cur {
            SetWindowPos(
                w,
                null_mut(),
                clamped.left,
                clamped.top,
                clamped.width(),
                clamped.height(),
                SWP_NOZORDER | SWP_NOACTIVATE,
            ) != 0
        } else {
            true
        }
    }
}

/// Enable or disable capture exclusion (`WDA_EXCLUDEFROMCAPTURE`) on a top-level `HWND`.
pub fn set_window_exclude_from_capture(hwnd: isize, exclude: bool) -> Result<(), u32> {
    let affinity = if exclude {
        WDA_EXCLUDEFROMCAPTURE
    } else {
        WDA_NONE
    };
    let ok = unsafe { SetWindowDisplayAffinity(hwnd as HWND, affinity) };
    if ok != 0 {
        Ok(())
    } else {
        Err(unsafe { GetLastError() })
    }
}

/// Query whether `WDA_EXCLUDEFROMCAPTURE` is currently enabled on `hwnd`.
pub fn get_window_exclude_from_capture(hwnd: isize) -> Result<bool, u32> {
    let mut affinity: u32 = 0;
    let ok = unsafe { GetWindowDisplayAffinity(hwnd as HWND, &mut affinity) };
    if ok != 0 {
        Ok((affinity & WDA_EXCLUDEFROMCAPTURE) == WDA_EXCLUDEFROMCAPTURE)
    } else {
        Err(unsafe { GetLastError() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, RegisterClassW, WNDCLASSW, WS_POPUP,
    };

    #[test]
    fn work_area_centering_and_clamping_avoids_docks_and_small_screens() {
        // 1920x1080 screen with a 72px bottom dock (e.g. SoupDock.exe) and 32px top bar
        let work = PhysicalRect::new(0, 32, 1920, 1008);
        let centered = compute_work_area_centered_rect(work, 1240, 780);
        assert!(centered.left >= work.left && centered.right <= work.right);
        assert!(centered.top >= work.top && centered.bottom <= work.bottom);
        assert_eq!(centered.width(), 1240);
        assert_eq!(centered.height(), 780);

        // Window larger than work area shrinks to fit inside work area
        let small_work = PhysicalRect::new(0, 40, 1366, 700);
        let shrunk = compute_work_area_centered_rect(small_work, 1600, 900);
        assert_eq!(shrunk, small_work);

        // Existing window partially hidden under bottom dock gets shifted up into work area
        let under_dock = PhysicalRect::new(300, 300, 1540, 1060);
        let clamped = clamp_rect_to_work_area(under_dock, work);
        assert_eq!(clamped.width(), 1240);
        assert_eq!(clamped.height(), 760);
        assert_eq!(clamped.bottom, work.bottom);
        assert!(clamped.top >= work.top);

        // Multi-monitor negative coordinates (left monitor with left dock)
        let left_work = PhysicalRect::new(-1840, 0, 0, 1040);
        let shifted = clamp_rect_to_work_area(PhysicalRect::new(-1920, 20, -680, 1080), left_work);
        assert!(shifted.left >= left_work.left && shifted.right <= left_work.right);
        assert!(shifted.top >= left_work.top && shifted.bottom <= left_work.bottom);
    }

    #[test]
    fn wda_exclude_from_capture_roundtrip_on_top_level_hwnd() {
        let class_name: Vec<u16> = "SnagSoupWdaTestWindow\0".encode_utf16().collect();
        let hinst = unsafe { GetModuleHandleW(null()) };
        let wc = WNDCLASSW {
            style: 0,
            lpfnWndProc: Some(DefWindowProcW),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: null_mut(),
            hCursor: null_mut(),
            hbrBackground: null_mut(),
            lpszMenuName: null(),
            lpszClassName: class_name.as_ptr(),
        };
        unsafe { RegisterClassW(&wc) };

        let hwnd = unsafe {
            CreateWindowExW(
                0,
                class_name.as_ptr(),
                null(),
                WS_POPUP,
                0,
                0,
                100,
                40,
                null_mut(),
                null_mut(),
                hinst,
                null(),
            )
        };
        assert!(!hwnd.is_null(), "top-level test HWND should be created");

        set_window_exclude_from_capture(hwnd as isize, true)
            .expect("SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE) should succeed");
        assert!(
            get_window_exclude_from_capture(hwnd as isize)
                .expect("GetWindowDisplayAffinity should succeed")
        );

        set_window_exclude_from_capture(hwnd as isize, false)
            .expect("SetWindowDisplayAffinity(WDA_NONE) should succeed");
        assert!(
            !get_window_exclude_from_capture(hwnd as isize)
                .expect("GetWindowDisplayAffinity should succeed")
        );

        let (left, top, width, height, dpi) = query_hwnd_physical_rect_and_dpi(hwnd as isize)
            .expect("query_hwnd_physical_rect_and_dpi should succeed on valid HWND");
        assert_eq!((left, top, width, height), (0, 0, 100, 40));
        assert!(dpi >= 96);
        assert!(query_hwnd_physical_rect_and_dpi(0).is_none());

        let _ = restore_and_focus_hwnd(hwnd as isize);
        assert_ne!(
            unsafe { windows_sys::Win32::UI::WindowsAndMessaging::IsWindowVisible(hwnd) },
            0
        );

        // Verify `position_window_physical(..., topmost=true, activate=true)` preserves
        // `WS_EX_TOOLWINDOW | WS_EX_TOPMOST` and strips `WS_CAPTION | WS_EX_WINDOWEDGE` so
        // AppBars/menubars never push the fullscreen overlay below `rcWork.top`.
        assert!(is_immersive_shell_flyout_class(
            "Windows.UI.Core.CoreWindow"
        ));
        assert!(is_immersive_shell_flyout_class(
            "XamlExplorerHostIslandWindow"
        ));
        assert!(!is_immersive_shell_flyout_class("Notepad"));

        unsafe {
            SetWindowLongW(
                hwnd,
                GWL_EXSTYLE,
                (WS_EX_TOOLWINDOW | WS_EX_WINDOWEDGE) as i32,
            );
        }
        assert!(position_window_physical(
            hwnd as isize,
            10,
            10,
            120,
            60,
            true,
            true
        ));
        let style_after = unsafe { GetWindowLongW(hwnd, GWL_STYLE) } as u32;
        let ex_after = unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) } as u32;
        assert_ne!(
            style_after & WS_POPUP,
            0,
            "active Selection Overlay HWND must use WS_POPUP"
        );
        assert_eq!(
            style_after & (WS_CAPTION | WS_THICKFRAME | WS_BORDER | WS_DLGFRAME),
            0,
            "active Selection Overlay HWND must strip caption/border styles"
        );
        assert_ne!(
            ex_after & WS_EX_TOOLWINDOW,
            0,
            "active Selection Overlay HWND must preserve WS_EX_TOOLWINDOW so AppBars don't shift it"
        );
        assert_eq!(
            ex_after & (WS_EX_WINDOWEDGE | WS_EX_DLGMODALFRAME),
            0,
            "active Selection Overlay HWND must strip window edge/modal frame styles"
        );

        let _ = hide_window_hwnd(hwnd as isize);
        assert_eq!(
            unsafe { windows_sys::Win32::UI::WindowsAndMessaging::IsWindowVisible(hwnd) },
            0
        );

        unsafe { DestroyWindow(hwnd) };
    }
}
