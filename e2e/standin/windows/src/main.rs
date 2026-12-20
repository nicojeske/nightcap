//! nightcap-standin (Windows): a stand-in for Nightcap, so e2e/run can be proven before Nightcap exists.
//!
//! It waits for a Steam launch (`HKCU\Software\Valve\Steam\RunningAppID` becomes non-zero), records the
//! game while it runs and writes one Recording in Nightcap's layout under `%LOCALAPPDATA%\Nightcap`
//! (`video\bg_<appid>_<UTC>\`: init/chunk segments, `session.mpd`, `nightcap.json`; stream 0 video, 1 Mix,
//! 2 Game, 3 Mic, 4 Voice, 5 Other), naming that root in the pointer file `%APPDATA%\Nightcap\root`.
//!
//! Crude, like the Linux stand-in: raw first, muxed once the game stops.
//! - video: Windows.Graphics.Capture of the game's window (a plain BGRA D3D11 device, so it works on the
//!   VM's basic display adapter), sampled at a constant rate and piped as raw frames into `ffmpeg.exe`;
//! - audio: one `wasrec.exe` per Track: process-tree loopback of the game's process (Game), of the
//!   voice-chat apps (Voice) and of the `--other` apps (Other; Nightcap will take every other session),
//!   and the default capture endpoint (Mic);
//! - every capture carries QPC times, so at stop each Track is shifted onto the video's clock, the Mix is
//!   mixed, and `ffmpeg.exe` writes the DASH layout.
//!
//! ```text
//! nightcap-standin [--fps 30] [--encoder libx264] [--game-exe fakegame.exe] [--voice Discord.exe,...]
//!                  [--other fakemusic.exe,...]
//! ```
//!
//! Status for the harness in `%LOCALAPPDATA%\nightcap-standin\status.json`; creating `stop` there finishes a
//! Recording in progress and quits. NIGHTCAP_STANDIN_BREAK breaks it on purpose (see the Linux stand-in).

#[cfg(windows)]
mod win;

fn main() {
    #[cfg(windows)]
    std::process::exit(win::main());
    #[cfg(not(windows))]
    {
        eprintln!("nightcap-standin for Windows: build it with --target x86_64-pc-windows-gnu");
        std::process::exit(2);
    }
}
