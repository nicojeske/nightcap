//! Nightcap. The platform-neutral parts (the DASH writer, IPC, Steam's file formats, the Tracks) are here;
//! what only one platform does is in its own module.

pub mod audio;
pub mod autostart;
pub mod buffer;
pub mod colour;
pub mod config;
pub mod devices;
pub mod encode;
pub mod feedback;
pub mod game_window;
pub mod games;
pub mod hotkey;
pub mod hub;
pub mod ipc;
#[cfg(target_os = "linux")]
pub mod linux;
pub mod logfile;
pub mod markers;
mod mic_cleaner;
pub mod power;
pub mod probe;
pub mod process_tracks;
pub mod recording;
pub mod removal;
pub mod report;
pub mod settings;
pub mod shell;
pub mod steam;
pub mod steam_recording;
pub mod supervisor;
pub mod tray;
pub mod update;
pub mod video_info;
pub mod warnings;
#[cfg(windows)]
pub mod windows;
pub mod workers;
