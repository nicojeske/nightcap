//! The Marker hotkey through `RegisterHotKey`, on a thread of its own: its presses arrive as messages of the
//! thread that registered it.

use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;

use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{HOT_KEY_MODIFIERS, MOD_NOREPEAT, RegisterHotKey, UnregisterHotKey};
use windows::Win32::UI::WindowsAndMessaging::{
    GetMessageW, MSG, PM_NOREMOVE, PeekMessageW, PostThreadMessageW, WM_APP, WM_HOTKEY,
};

use crate::hotkey::Hotkey;
use crate::hub::Hub;
use crate::markers::key::{Binder, Kind};

/// Tells the thread that a hotkey waits in its channel.
const REBIND: u32 = WM_APP;
const ID: i32 = 1;

type Request = (Option<Hotkey>, Sender<Result<(), String>>);

pub struct Windows {
    thread: u32,
    requests: Sender<Request>,
    bound: Mutex<Option<String>>,
}

pub fn binder(hub: Arc<Hub>) -> Box<dyn Binder> {
    let (requests, received) = mpsc::channel();
    let (started, thread_id) = mpsc::channel();
    let spawned = thread::Builder::new().name("hotkey".into()).spawn(move || run(&hub, &received, &started));
    let thread = match spawned {
        Ok(_) => thread_id.recv().unwrap_or(0),
        Err(e) => {
            log::error!("can't start the hotkey thread: {e}");
            0
        }
    };
    Box::new(Windows { thread, requests, bound: Mutex::default() })
}

fn run(hub: &Hub, requests: &Receiver<Request>, started: &Sender<u32>) {
    let mut message = MSG::default();
    // SAFETY: the calls only touch `message` and this thread's own queue, which the first makes
    unsafe {
        let _ = PeekMessageW(&mut message, None, 0, 0, PM_NOREMOVE);
        let _ = started.send(GetCurrentThreadId());
        while GetMessageW(&mut message, None, 0, 0).0 > 0 {
            match message.message {
                WM_HOTKEY => hub.marker(),
                REBIND => {
                    for (hotkey, done) in requests.try_iter() {
                        let _ = done.send(register(hotkey));
                    }
                }
                _ => {}
            }
        }
    }
}

/// On the hotkey thread.
fn register(hotkey: Option<Hotkey>) -> Result<(), String> {
    // SAFETY: a hotkey of the calling thread's queue; failing if none is registered is fine
    let _ = unsafe { UnregisterHotKey(None, ID) };
    let Some(hotkey) = hotkey else { return Ok(()) };
    let (modifiers, key) = hotkey.windows().ok_or("Windows has no such key")?;
    // SAFETY: as above
    unsafe { RegisterHotKey(None, ID, HOT_KEY_MODIFIERS(modifiers) | MOD_NOREPEAT, key) }.map_err(|e| {
        log::warn!("can't register {hotkey}: {e}");
        "another program already uses that key, or Windows keeps it".into()
    })
}

impl Binder for Windows {
    fn kind(&self) -> Kind {
        Kind::Windows
    }

    fn bind(&self, hotkey: Option<Hotkey>) -> Result<(), String> {
        let (done, result) = mpsc::channel();
        let gone = "the hotkey thread is gone";
        self.requests.send((hotkey, done)).map_err(|_| gone)?;
        // SAFETY: a message without pointers
        unsafe { PostThreadMessageW(self.thread, REBIND, WPARAM(0), LPARAM(0)) }.map_err(|_| gone)?;
        let result = result.recv().map_err(|_| gone)?;
        let now = hotkey.filter(|_| result.is_ok()).map(|h| h.to_string());
        *self.bound.lock().unwrap_or_else(PoisonError::into_inner) = now;
        result
    }

    fn bound(&self) -> Option<String> {
        self.bound.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}
