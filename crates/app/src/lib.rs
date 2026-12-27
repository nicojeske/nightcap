//! Nightcap. The platform-neutral parts (the DASH writer, IPC, Steam's file formats, the Tracks) are here;
//! what only one platform does is in its own module.

pub mod audio;
pub mod config;
pub mod encode;
pub mod ipc;
#[cfg(target_os = "linux")]
pub mod linux;
pub mod process_tracks;
pub mod recording;
pub mod steam;
#[cfg(windows)]
pub mod windows;
