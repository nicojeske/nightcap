//! What only Linux does: finding Games under Steam's reaper, the Vulkan layer's socket, and the worker that
//! captures them.

pub mod audio_capture;
pub mod daemon;
pub mod devices;
mod gpu;
pub mod layer;
pub mod portal;
mod power;
pub mod procs;
pub mod routing;
mod skips;
pub mod worker;
mod x11;

/// Exits successfully if `av1_nvenc` opens on this PC.
pub fn probe_av1() -> ! {
    gpu::probe_av1()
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
