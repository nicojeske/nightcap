//! What only Linux does: finding Games under Steam's reaper, the Vulkan layer's socket, and the worker that
//! captures them.

pub mod audio_capture;
pub mod daemon;
pub mod devices;
mod gpu;
pub mod layer;
pub mod portal;
pub mod procs;
pub mod routing;
pub mod worker;
mod x11;

/// Prints what this PC records with and leaves the process without the driver's teardown: see `worker::run`.
pub fn probe() -> ! {
    use std::io::Write as _;

    let probe = serde_json::to_string(&gpu::probe()).unwrap_or_default();
    let mut out = std::io::stdout();
    let written = writeln!(out, "{probe}").and_then(|()| out.flush());
    // SAFETY: flushed above; the log isn't buffered
    unsafe { libc::_exit(i32::from(written.is_err())) }
}

#[path = "../../../layer/src/protocol.rs"]
pub mod protocol;

/// `CLOCK_MONOTONIC` in microseconds.
pub fn now_us() -> i64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: writes into the timespec
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec * 1_000_000 + ts.tv_nsec / 1000
}
