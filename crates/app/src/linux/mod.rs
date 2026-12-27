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
mod ring;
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

pub use protocol::now_us;
