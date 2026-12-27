//! Topmost, click-through, capture-excluded Win32 dashed border overlay (`RecordingRegionBorder`)
//! that highlights the active video recording region on screen without appearing in the recorded MP4.

use std::mem::size_of;
use std::ptr::{null, null_mut};
use std::sync::Once;

use snagsoup_win_platform::dpi::PhysicalRect;
use windows_sys::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Dwm::{
    DWMNCRP_DISABLED, DWMWA_NCRENDERING_POLICY, DWMWA_TRANSITIONS_FORCEDISABLED,
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND, DwmSetWindowAttribute,
};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, CombineRgn, CreateRectRgn, CreateSolidBrush, DeleteObject, EndPaint, FillRect,
    InvalidateRect, PAINTSTRUCT, RGN_DIFF, SetWindowRgn, UpdateWindow,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetClientRect,
    GetWindowLongPtrW, HWND_TOPMOST, LWA_ALPHA, LWA_COLORKEY, RegisterClassW, SW_HIDE,
    SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW,
    SetLayeredWindowAttributes, SetWindowLongPtrW, SetWindowPos, ShowWindow, WM_ERASEBKGND,
    WM_NCHITTEST, WM_PAINT, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

use crate::exclude_capture::set_window_exclude_from_capture;

/// `HTTRANSPARENT` hit-test result so mouse input passes straight through the border window.
const HTTRANSPARENT: isize = -1;

/// Transparent color key (`#FF00FF`) used for gaps between border dashes.
const TRANSPARENT_KEY: COLORREF = 0x00FF_00FF;

/// Red accent (`#EF4444` in `0x00BBGGRR` Win32 `COLORREF` layout) while recording.
const COLOR_RECORDING: COLORREF = 0x0044_44EF;

/// Amber accent (`#F59E0B` in `0x00BBGGRR` Win32 `COLORREF` layout) while paused.
const COLOR_PAUSED: COLORREF = 0x000B_9EF5;

/// Visual state of the recording region border.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordingBorderState {
    Recording,
    Paused,
}

impl RecordingBorderState {
    fn colorref(self) -> COLORREF {
        match self {
            Self::Recording => COLOR_RECORDING,
            Self::Paused => COLOR_PAUSED,
        }
    }
}

/// Computed screen geometry for the hollow border window and its window-local cutout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BorderGeometry {
    /// Outer window rect in virtual-desktop physical screen coordinates.
    pub outer: PhysicalRect,
    /// Inner hollow cutout rect in window-local coordinates (`0..outer.width()`, `0..outer.height()`).
    pub hole_local: PhysicalRect,
    /// Border thickness in physical pixels.
    pub thickness: i32,
}

/// Compute the outer window rect and window-local hollow cutout for `selection`.
///
/// The border sits **outside** `selection` by `thickness` pixels so it never obscures recorded
/// pixels. When an edge of `selection` touches or approaches `monitor_rect`'s boundary (including
/// fullscreen recordings), that edge clamps inward to stay visible on the monitor while
/// `WDA_EXCLUDEFROMCAPTURE` keeps it out of the recorded video.
pub fn compute_border_rects(
    selection: PhysicalRect,
    monitor_rect: Option<PhysicalRect>,
    thickness: i32,
) -> BorderGeometry {
    let t = thickness.max(2);
    let mut outer = PhysicalRect::new(
        selection.left - t,
        selection.top - t,
        selection.right + t,
        selection.bottom + t,
    );

    if let Some(mon) = monitor_rect {
        outer.left = outer.left.max(mon.left);
        outer.top = outer.top.max(mon.top);
        outer.right = outer.right.min(mon.right);
        outer.bottom = outer.bottom.min(mon.bottom);
    }

    let hole_screen_left = selection.left.max(outer.left + t);
    let hole_screen_top = selection.top.max(outer.top + t);
    let hole_screen_right = selection.right.min(outer.right - t);
    let hole_screen_bottom = selection.bottom.min(outer.bottom - t);

    let hole_local = PhysicalRect::new(
        hole_screen_left - outer.left,
        hole_screen_top - outer.top,
        hole_screen_right - outer.left,
        hole_screen_bottom - outer.top,
    );

    BorderGeometry {
        outer,
        hole_local,
        thickness: t,
    }
}

/// Pack `(thickness, colorref)` into a single `isize` stored in `GWLP_USERDATA`.
/// Lower 24 bits: `COLORREF`, next 8 bits: `thickness` (clamped 2..=32).
fn pack_user_data(thickness: i32, color: COLORREF) -> isize {
    let t = thickness.clamp(2, 32) as usize;
    let c = (color as usize) & 0x00FF_FFFF;
    ((t << 24) | c) as isize
}

fn unpack_user_data(data: isize) -> (i32, COLORREF) {
    let bits = data as usize;
    let t = ((bits >> 24) & 0xFF) as i32;
    let c = (bits & 0x00FF_FFFF) as COLORREF;
    (t.max(2), if c == 0 { COLOR_RECORDING } else { c })
}

fn register_border_class() -> Vec<u16> {
    static REGISTER_ONCE: Once = Once::new();
    let class_name: Vec<u16> = "SnagSoupRecordingBorderWnd\0".encode_utf16().collect();
    REGISTER_ONCE.call_once(|| {
        let hinst = unsafe { GetModuleHandleW(null()) };
        let wc = WNDCLASSW {
            style: 0,
            lpfnWndProc: Some(border_wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: null_mut(),
            hCursor: null_mut(),
            hbrBackground: null_mut(),
            lpszMenuName: null(),
            lpszClassName: class_name.as_ptr(),
        };
        unsafe {
            RegisterClassW(&wc);
        }
    });
    class_name
}

unsafe extern "system" fn border_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_ERASEBKGND => 1,
        WM_NCHITTEST => HTTRANSPARENT,
        WM_PAINT => {
            let mut ps: PAINTSTRUCT = unsafe { std::mem::zeroed() };
            let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
            if !hdc.is_null() {
                let mut rc: RECT = unsafe { std::mem::zeroed() };
                unsafe { GetClientRect(hwnd, &mut rc) };
                let w = rc.right - rc.left;
                let h = rc.bottom - rc.top;

                let (thickness, accent_color) =
                    unpack_user_data(unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) });

                let key_brush = unsafe { CreateSolidBrush(TRANSPARENT_KEY) };
                let accent_brush = unsafe { CreateSolidBrush(accent_color) };

                // Clear entire frame to transparent color key so dash gaps are see-through.
                unsafe { FillRect(hdc, &rc, key_brush) };

                let dash = (thickness * 3).max(8);
                let gap = (thickness * 2).max(5);
                let step = dash + gap;

                // Top & bottom horizontal dashed edges
                let mut x = 0;
                while x < w {
                    let x_end = (x + dash).min(w);
                    let top_r = RECT {
                        left: x,
                        top: 0,
                        right: x_end,
                        bottom: thickness.min(h),
                    };
                    let bot_r = RECT {
                        left: x,
                        top: (h - thickness).max(0),
                        right: x_end,
                        bottom: h,
                    };
                    unsafe {
                        FillRect(hdc, &top_r, accent_brush);
                        FillRect(hdc, &bot_r, accent_brush);
                    }
                    x += step;
                }

                // Left & right vertical dashed edges
                let mut y = 0;
                while y < h {
                    let y_end = (y + dash).min(h);
                    let left_r = RECT {
                        left: 0,
                        top: y,
                        right: thickness.min(w),
                        bottom: y_end,
                    };
                    let right_r = RECT {
                        left: (w - thickness).max(0),
                        top: y,
                        right: w,
                        bottom: y_end,
                    };
                    unsafe {
                        FillRect(hdc, &left_r, accent_brush);
                        FillRect(hdc, &right_r, accent_brush);
                    }
                    y += step;
                }

                unsafe {
                    DeleteObject(accent_brush);
                    DeleteObject(key_brush);
                    EndPaint(hwnd, &ps);
                }
            }
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// RAII handle to the topmost, click-through, capture-excluded dashed border window
/// surrounding an active screen recording region.
pub struct RecordingRegionBorder {
    hwnd: isize,
    thickness: i32,
    state: RecordingBorderState,
}

impl RecordingRegionBorder {
    /// Create and show a dashed recording border around `selection`.
    ///
    /// Must be called on the UI thread running a Win32 message loop.
    pub fn show(
        selection: PhysicalRect,
        monitor_rect: Option<PhysicalRect>,
        scale_factor: f32,
    ) -> Option<Self> {
        let thickness = (3.0 * scale_factor.max(1.0)).round() as i32;
        let geom = compute_border_rects(selection, monitor_rect, thickness);
        let w = geom.outer.width();
        let h = geom.outer.height();
        if w <= 0 || h <= 0 {
            return None;
        }

        let class_name = register_border_class();
        let hinst = unsafe { GetModuleHandleW(null()) };
        let ex_style =
            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;

        let hwnd = unsafe {
            CreateWindowExW(
                ex_style,
                class_name.as_ptr(),
                null(),
                WS_POPUP,
                geom.outer.left,
                geom.outer.top,
                w,
                h,
                null_mut(),
                null_mut(),
                hinst,
                null(),
            )
        };
        if hwnd.is_null() {
            return None;
        }

        unsafe {
            SetWindowLongPtrW(
                hwnd,
                GWLP_USERDATA,
                pack_user_data(geom.thickness, RecordingBorderState::Recording.colorref()),
            );

            // Disable Windows 11 DWM rounded corners, shadow, and fade transitions.
            let disable_nc = DWMNCRP_DISABLED as u32;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_NCRENDERING_POLICY as u32,
                &disable_nc as *const _ as *const _,
                size_of::<u32>() as u32,
            );
            let no_round = DWMWCP_DONOTROUND as u32;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE as u32,
                &no_round as *const _ as *const _,
                size_of::<u32>() as u32,
            );
            let disable_transitions = 1u32;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_TRANSITIONS_FORCEDISABLED as u32,
                &disable_transitions as *const _ as *const _,
                size_of::<u32>() as u32,
            );

            // Punch out the interior so DWM only composites the thin border strips.
            let outer_rgn = CreateRectRgn(0, 0, w, h);
            if !outer_rgn.is_null() {
                let hole = geom.hole_local;
                if hole.width() > 0 && hole.height() > 0 {
                    let inner_rgn = CreateRectRgn(hole.left, hole.top, hole.right, hole.bottom);
                    if !inner_rgn.is_null() {
                        CombineRgn(outer_rgn, outer_rgn, inner_rgn, RGN_DIFF);
                        DeleteObject(inner_rgn);
                    }
                }
                // `SetWindowRgn` takes ownership of `outer_rgn` on success.
                if SetWindowRgn(hwnd, outer_rgn, 0) == 0 {
                    DeleteObject(outer_rgn);
                }
            }

            // Transparent dash gaps + crisp high-opacity dashes.
            let _ =
                SetLayeredWindowAttributes(hwnd, TRANSPARENT_KEY, 235, LWA_COLORKEY | LWA_ALPHA);
        }

        // Exclude from WGC / DXGI screen capture so the border never appears in the MP4.
        let _ = set_window_exclude_from_capture(hwnd as isize, true);

        unsafe {
            let _ = SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                geom.outer.left,
                geom.outer.top,
                w,
                h,
                SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_NOMOVE | SWP_NOSIZE,
            );
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            let _ = InvalidateRect(hwnd, null(), 1);
            let _ = UpdateWindow(hwnd);
        }

        Some(Self {
            hwnd: hwnd as isize,
            thickness: geom.thickness,
            state: RecordingBorderState::Recording,
        })
    }

    /// Underlying Win32 `HWND` handle.
    pub fn hwnd(&self) -> isize {
        self.hwnd
    }

    /// Update border color to reflect active recording vs paused state.
    pub fn set_state(&mut self, state: RecordingBorderState) {
        if self.state == state || self.hwnd == 0 {
            return;
        }
        self.state = state;
        let w = self.hwnd as HWND;
        unsafe {
            SetWindowLongPtrW(
                w,
                GWLP_USERDATA,
                pack_user_data(self.thickness, state.colorref()),
            );
            let _ = InvalidateRect(w, null(), 1);
            let _ = UpdateWindow(w);
        }
    }

    /// Hide and destroy the border window immediately.
    pub fn close(&mut self) {
        if self.hwnd != 0 {
            let w = self.hwnd as HWND;
            self.hwnd = 0;
            unsafe {
                let _ = ShowWindow(w, SW_HIDE);
                let _ = DestroyWindow(w);
            }
        }
    }
}

impl Drop for RecordingRegionBorder {
    fn drop(&mut self) {
        self.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exclude_capture::get_window_exclude_from_capture;
    use windows_sys::Win32::UI::WindowsAndMessaging::{GWL_EXSTYLE, GetWindowLongW, IsWindow};

    #[test]
    fn border_geometry_sits_outside_partial_selection() {
        let mon = PhysicalRect::new(0, 0, 1920, 1080);
        let sel = PhysicalRect::new(100, 120, 700, 520);
        let geom = compute_border_rects(sel, Some(mon), 3);

        assert_eq!(geom.outer, PhysicalRect::new(97, 117, 703, 523));
        // Hole matches selection exactly (zero pixels of recorded area occluded).
        assert_eq!(geom.hole_local, PhysicalRect::new(3, 3, 603, 403));
        assert_eq!(geom.hole_local.width(), sel.width());
        assert_eq!(geom.hole_local.height(), sel.height());
    }

    #[test]
    fn border_geometry_clamps_inward_on_fullscreen_and_edges() {
        let mon = PhysicalRect::new(-1920, 0, 0, 1080);
        // Fullscreen on secondary left monitor
        let geom = compute_border_rects(mon, Some(mon), 4);
        assert_eq!(geom.outer, mon);
        assert_eq!(geom.hole_local, PhysicalRect::new(4, 4, 1916, 1076));

        // Partial selection touching top-left corner
        let corner_sel = PhysicalRect::new(-1920, 0, -1320, 400);
        let corner_geom = compute_border_rects(corner_sel, Some(mon), 3);
        assert_eq!(corner_geom.outer, PhysicalRect::new(-1920, 0, -1317, 403));
        assert_eq!(corner_geom.hole_local, PhysicalRect::new(3, 3, 600, 400));
    }

    #[test]
    fn border_window_is_click_through_topmost_and_capture_excluded() {
        let mon = PhysicalRect::new(0, 0, 1920, 1080);
        let sel = PhysicalRect::new(100, 100, 420, 340);
        let mut border = RecordingRegionBorder::show(sel, Some(mon), 1.0)
            .expect("RecordingRegionBorder::show should create a valid HWND");
        let hwnd = border.hwnd();
        assert_ne!(hwnd, 0);

        let ex = unsafe { GetWindowLongW(hwnd as HWND, GWL_EXSTYLE) } as u32;
        assert_ne!(ex & WS_EX_TRANSPARENT, 0, "border must be click-through");
        assert_ne!(ex & WS_EX_LAYERED, 0, "border must be layered");
        assert_ne!(ex & WS_EX_TOPMOST, 0, "border must be topmost");
        assert_ne!(ex & WS_EX_TOOLWINDOW, 0, "border must stay off taskbar");
        assert_ne!(ex & WS_EX_NOACTIVATE, 0, "border must not steal focus");

        assert!(
            get_window_exclude_from_capture(hwnd).expect("GetWindowDisplayAffinity should succeed"),
            "border must be excluded from capture via WDA_EXCLUDEFROMCAPTURE"
        );

        border.set_state(RecordingBorderState::Paused);
        border.set_state(RecordingBorderState::Recording);

        border.close();
        assert_eq!(border.hwnd(), 0);
        assert_eq!(unsafe { IsWindow(hwnd as HWND) }, 0);
    }
}
