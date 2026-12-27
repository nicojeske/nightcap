//! What only Windows does: finding Games through Steam's registry key, and the worker that captures a Game
//! window (Windows.Graphics.Capture) and the Tracks (WASAPI process loopback and the mic).

mod audio_capture;
mod capture;
mod convert;
pub mod daemon;
mod display;
mod frames;
pub mod hotkey;
mod procs;
pub mod registry;
mod session;
mod tracks;
mod window;
pub mod worker;

pub use tracks::devices;

/// What this PC records with: a few frames go through each encoder.
pub fn probe() -> crate::probe::Probe {
    frames::probe()
}

use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};

/// The performance counter in microseconds: the clock WGC frames and WASAPI packets are stamped with.
fn now_us() -> i64 {
    let (mut count, mut frequency) = (0i64, 0i64);
    // SAFETY: writes into the two integers; neither call fails since Windows XP
    unsafe {
        let _ = QueryPerformanceCounter(&mut count);
        let _ = QueryPerformanceFrequency(&mut frequency);
    }
    (i128::from(count) * 1_000_000 / i128::from(frequency.max(1))) as i64
}

/// Makes this process see windows' sizes and places in real pixels on scaled screens. Fails, harmlessly,
/// where the executable's manifest says so already.
pub fn real_pixels() {
    use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext};
    // SAFETY: a documented constant
    let _ = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
}
