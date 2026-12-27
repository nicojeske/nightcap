//! Nightcap. The platform-neutral parts (the DASH writer, IPC, Steam's file formats, the Tracks) are here;
//! what only one platform does is in its own module.

pub mod audio;
pub mod config;
pub mod encode;
pub mod ipc;
pub mod recording;
pub mod steam;
