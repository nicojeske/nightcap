//! Sleep, logout and shutdown on Windows: a hidden top-level window gets the messages, and answers only once
//! the Recording is finished.

use std::sync::OnceLock;
use std::sync::mpsc::Sender;
use std::thread;
use std::time::Duration;

use anyhow::{Context as _, Result};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Shutdown::ShutdownBlockReasonCreate;
use windows::Win32::System::Threading::SetProcessShutdownParameters;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, MSG, PBT_APMRESUMEAUTOMATIC, PBT_APMRESUMESUSPEND,
    PBT_APMSUSPEND, RegisterClassW, WINDOW_EX_STYLE, WM_ENDSESSION, WM_POWERBROADCAST, WM_QUERYENDSESSION, WNDCLASSW,
    WS_OVERLAPPED,
};
use windows::core::{PCWSTR, w};

use crate::power::{Power, SLEEP_LIMIT, announce};

/// The window's class, by which it is found.
const CLASS: PCWSTR = w!("NightcapSession");

static EVENTS: OnceLock<Sender<Power>> = OnceLock::new();

/// Announces to `events` what Windows says.
pub fn watch(events: Sender<Power>) -> Result<()> {
    let _ = EVENTS.set(events);
    // shut down before the workers (which are at the lowest level), so it can end their Recording
    // SAFETY: plain values
    if let Err(e) = unsafe { SetProcessShutdownParameters(0x3FF, 0) } {
        log::warn!("can't ask to be shut down first: {e}");
    }
    thread::Builder::new()
        .name("session".into())
        .spawn(|| {
            if let Err(e) = messages() {
                log::error!("no word from Windows about sleep and shutdown: {e:#}");
            }
        })
        .context("listening for sleep and shutdown")?;
    Ok(())
}

fn messages() -> Result<()> {
    // SAFETY: a class and a window of our own, on this thread, which runs their messages
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let class = WNDCLASSW {
            lpfnWndProc: Some(window),
            lpszClassName: CLASS,
            hInstance: instance.into(),
            ..Default::default()
        };
        RegisterClassW(&class);
        let window = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            CLASS,
            w!("Nightcap"),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(instance.into()),
            None,
        )?;
        ShutdownBlockReasonCreate(window, w!("Finishing the Recording"))?;
        let mut message = MSG::default();
        while GetMessageW(&mut message, None, 0, 0).0 > 0 {
            DispatchMessageW(&message);
        }
    }
    Ok(())
}

unsafe extern "system" fn window(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let events = EVENTS.get();
    match (message, events) {
        (WM_POWERBROADCAST, Some(events)) => {
            match wparam.0 as u32 {
                PBT_APMSUSPEND => announce(events, Power::Sleep, SLEEP_LIMIT + Duration::from_secs(1)),
                PBT_APMRESUMEAUTOMATIC | PBT_APMRESUMESUSPEND => drop(events.send(Power::Wake)),
                _ => {}
            }
            LRESULT(1)
        }
        (WM_QUERYENDSESSION, _) => LRESULT(1),
        // only now is it sure that the session ends
        (WM_ENDSESSION, Some(events)) => {
            if wparam.0 != 0 {
                announce(events, Power::Shutdown, Duration::from_secs(30));
            }
            LRESULT(0)
        }
        // SAFETY: passes the message on unchanged
        _ => unsafe { DefWindowProcW(window, message, wparam, lparam) },
    }
}
