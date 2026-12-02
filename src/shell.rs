//! Whether the user can see the graph window.

use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{HWND, RECT};
use windows_sys::Win32::Graphics::Dwm::{
    DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS,
};
use windows_sys::Win32::Graphics::Gdi::{IntersectRect, MonitorFromRect, MONITOR_DEFAULTTONULL};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::wide;

/// Cloaked windows are "visible" but not drawn, e.g. when they're on another virtual desktop.
pub unsafe fn is_cloaked(hwnd: HWND) -> bool {
    let mut cloaked = 0u32;
    DwmGetWindowAttribute(
        hwnd,
        DWMWA_CLOAKED as u32,
        &mut cloaked as *mut u32 as *mut c_void,
        4,
    ) == 0
        && cloaked != 0
}

pub unsafe fn on_a_screen(hwnd: HWND) -> bool {
    !MonitorFromRect(&frame(hwnd), MONITOR_DEFAULTTONULL).is_null()
}

/// The visible frame, without the invisible resize borders Windows 10+ adds around windows.
unsafe fn frame(hwnd: HWND) -> RECT {
    let mut r: RECT = zeroed();
    let ok = DwmGetWindowAttribute(
        hwnd,
        DWMWA_EXTENDED_FRAME_BOUNDS as u32,
        &mut r as *mut RECT as *mut c_void,
        size_of::<RECT>() as u32,
    ) == 0;
    if !ok {
        GetWindowRect(hwnd, &mut r);
    }
    r
}

/// Whether the user can see `hwnd` right now: shown, on this virtual desktop, on a screen, and
/// not covered by another window.
pub unsafe fn in_view(hwnd: HWND) -> bool {
    if IsWindowVisible(hwnd) == 0 || IsIconic(hwnd) != 0 || is_cloaked(hwnd) || !on_a_screen(hwnd) {
        return false;
    }
    let r = frame(hwnd);
    let tray = FindWindowW(wide("Shell_TrayWnd").as_ptr(), null());
    let taskbar_thread = GetWindowThreadProcessId(tray, null_mut());
    let mut w = GetWindow(hwnd, GW_HWNDPREV);
    while !w.is_null() {
        if covers(w, &r, taskbar_thread) {
            return false;
        }
        w = GetWindow(w, GW_HWNDPREV);
    }
    true
}

unsafe fn covers(w: HWND, r: &RECT, taskbar_thread: u32) -> bool {
    if IsWindowVisible(w) == 0 || IsIconic(w) != 0 || is_cloaked(w) {
        return false;
    }
    // Click-through and fully transparent overlays (games, GPU tools) can't be seen.
    let ex = GetWindowLongW(w, GWL_EXSTYLE) as u32;
    if ex & WS_EX_TRANSPARENT != 0 {
        return false;
    }
    if ex & WS_EX_LAYERED != 0 {
        let (mut alpha, mut flags) = (255u8, 0);
        if GetLayeredWindowAttributes(w, null_mut(), &mut alpha, &mut flags) != 0
            && flags & LWA_ALPHA != 0
            && alpha == 0
        {
            return false;
        }
    }
    // The taskbar and its tooltips and flyouts are on top while the tray icon is clicked.
    if taskbar_thread != 0 && GetWindowThreadProcessId(w, null_mut()) == taskbar_thread {
        return false;
    }
    let mut class = [0u16; 64];
    let len = GetClassNameW(w, class.as_mut_ptr(), class.len() as i32).max(0) as usize;
    let class = String::from_utf16_lossy(&class[..len]);
    if matches!(
        class.as_str(),
        "Shell_TrayWnd"
            | "Shell_SecondaryTrayWnd"
            | "NotifyIconOverflowWindow"
            | "TopLevelWindowForOverflowXamlIsland"
            | "Xaml_WindowedPopupClass"
            | "tooltips_class32"
            | "#32768"
    ) {
        return false;
    }
    let mut overlap: RECT = zeroed();
    IntersectRect(&mut overlap, r, &frame(w)) != 0
}
