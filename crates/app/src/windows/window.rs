//! The Game window: the largest visible, non-minimized top-level window of the Game's processes. One that
//! is minimized later stays the Game window.

use std::collections::HashSet;

use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClientRect, GetForegroundWindow, GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible,
};
use windows::core::BOOL;

use crate::game_window::{area, qualifies};

struct Search<'a> {
    pids: &'a HashSet<u32>,
    except: isize,
    /// The largest so far: its handle and area.
    best: Option<(isize, u64)>,
}

/// The largest window that can be the Game window among those of the processes `pids`, but for `except`, and
/// its area.
pub fn largest(pids: &HashSet<u32>, except: Option<isize>) -> Option<(isize, u64)> {
    let mut search = Search { pids, except: except.unwrap_or(0), best: None };
    // SAFETY: the callback gets the pointer to `search`, which outlives the call
    let _ = unsafe { EnumWindows(Some(look), LPARAM((&raw mut search) as isize)) };
    search.best
}

fn handle(window: isize) -> HWND {
    HWND(window as *mut _)
}

/// Whether the window `window` is still there: it exists and isn't hidden (a minimized one is visible).
pub fn there(window: isize) -> bool {
    // SAFETY: any value may be asked about
    unsafe { IsWindow(Some(handle(window))).as_bool() && IsWindowVisible(handle(window)).as_bool() }
}

pub fn minimized(window: isize) -> bool {
    // SAFETY: any value may be asked about
    unsafe { IsIconic(handle(window)) }.as_bool()
}

pub fn in_foreground(window: isize) -> bool {
    // SAFETY: no arguments
    unsafe { GetForegroundWindow() == handle(window) }
}

unsafe extern "system" fn look(window: HWND, search: LPARAM) -> BOOL {
    // SAFETY: the pointer `largest` passed, used only during its call
    let search = unsafe { &mut *(search.0 as *mut Search) };
    let mut pid = 0;
    let mut client = RECT::default();
    let mut cloaked = 0u32;
    // SAFETY: a window from the enumeration; out parameters of the sizes given
    unsafe {
        GetWindowThreadProcessId(window, Some(&mut pid));
        let ours = search.pids.contains(&pid) && window.0 as isize != search.except;
        if !ours || !IsWindowVisible(window).as_bool() || IsIconic(window).as_bool() {
            return true.into();
        }
        let _ = DwmGetWindowAttribute(window, DWMWA_CLOAKED, (&raw mut cloaked).cast(), 4);
        if cloaked != 0 || GetClientRect(window, &mut client).is_err() {
            return true.into();
        }
    }
    // even, as recorded: the chroma has half the resolution
    let (width, height) = ((client.right - client.left).max(0) as u32, (client.bottom - client.top).max(0) as u32);
    let size = area(width & !1, height & !1);
    if qualifies(width, height) && search.best.is_none_or(|(_, best)| size > best) {
        search.best = Some((window.0 as isize, size));
    }
    true.into()
}
