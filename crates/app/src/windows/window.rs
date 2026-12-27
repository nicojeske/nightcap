//! The Game window: the largest visible, non-minimized top-level window of the Game's processes.

use std::collections::HashSet;

use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClientRect, GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible,
};
use windows::core::BOOL;

/// Smaller windows are helpers and popouts.
const SMALLEST: (i32, i32) = (320, 240);

struct Search<'a> {
    pids: &'a HashSet<u32>,
    /// The largest so far: its area and handle.
    best: Option<(i64, isize)>,
}

/// The handle of the Game window among the processes `pids`, if one of them has a window that qualifies.
pub fn game_window(pids: &HashSet<u32>) -> Option<isize> {
    let mut search = Search { pids, best: None };
    // SAFETY: the callback gets the pointer to `search`, which outlives the call
    let _ = unsafe { EnumWindows(Some(look), LPARAM((&raw mut search) as isize)) };
    search.best.map(|(_, window)| window)
}

/// Whether the window `window` still exists.
pub fn exists(window: isize) -> bool {
    // SAFETY: any value may be asked about
    unsafe { IsWindow(Some(HWND(window as *mut _))) }.as_bool()
}

unsafe extern "system" fn look(window: HWND, search: LPARAM) -> BOOL {
    // SAFETY: the pointer `game_window` passed, used only during its call
    let search = unsafe { &mut *(search.0 as *mut Search) };
    let mut pid = 0;
    let mut client = RECT::default();
    let mut cloaked = 0u32;
    // SAFETY: a window from the enumeration; out parameters of the sizes given
    unsafe {
        GetWindowThreadProcessId(window, Some(&mut pid));
        if !search.pids.contains(&pid) || !IsWindowVisible(window).as_bool() || IsIconic(window).as_bool() {
            return true.into();
        }
        let _ = DwmGetWindowAttribute(window, DWMWA_CLOAKED, (&raw mut cloaked).cast(), 4);
        if cloaked != 0 || GetClientRect(window, &mut client).is_err() {
            return true.into();
        }
    }
    let (width, height) = (client.right - client.left, client.bottom - client.top);
    let area = i64::from(width) * i64::from(height);
    if width >= SMALLEST.0 && height >= SMALLEST.1 && search.best.is_none_or(|(best, _)| area > best) {
        search.best = Some((area, window.0 as isize));
    }
    true.into()
}
