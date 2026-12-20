# nightcap-standin: the stand-in recorder

Stands in for Nightcap until Nightcap exists, so `e2e/run` and its checks could be built and proven first. Built in "Build e2e/run with the stand-in recorder and the analysis checks" (nicojeske/nightcap#19). It isn't part of Nightcap and nothing in Nightcap should copy it: it records the way Nightcap is meant to, but crudely.

From the outside it behaves like Nightcap: it starts idle, notices a Steam launch by itself, records the game while it runs, and leaves one **Recording** in Nightcap's layout under Nightcap's root, named in the pointer file ("What format and folder layout does Nightcap write?", nicojeske/nightcap#11). Unlike Nightcap it captures raw first and muxes once the game has stopped, so there is no live Buffer, no trimming and no crash recovery.

| | Linux (`linux/`) | Windows (`windows/`) |
|---|---|---|
| Runs as | `nightcap-standin`, Python (standard library only) on the system's python3 | `nightcap-standin.exe`, Rust, cross-built with mingw |
| Root / pointer file | `~/.local/share/nightcap` / `~/.config/nightcap/root` | `%LOCALAPPDATA%\Nightcap` / `%APPDATA%\Nightcap\root` |
| Notices a game | a `reaper SteamLaunch AppId=<id>` process (not `Install=1`) | `HKCU\Software\Valve\Steam\RunningAppID` ≠ 0 |
| Video | obs-vkcapture's Vulkan layer in the game hands its frames (dmabuf) to `vkrecv`, which encodes with NVENC at 60 fps | Windows.Graphics.Capture of the game's window (`--game-exe`, default `fakegame.exe`), plain BGRA D3D11 device, raw frames at 30 fps into `ffmpeg.exe` (libx264) |
| Game track | streams of the reaper's descendants | process loopback of the window's process tree (`wasrec.exe`) |
| Voice track | streams of the voice-chat apps (Discord, Vesktop) | process loopback of the first `--voice` process (Discord.exe) |
| Other track | every other stream playing to a sink | process loopback of the first `--other` process (fakemusic.exe); Nightcap will take every other session |
| Mic track | the default source | the default capture endpoint (VB-CABLE's "CABLE Output" in the VM) |
| Clock | `vkrecv` notes the wall clock of its first frame; ffmpeg records the Tracks through pipewire-pulse with wall-clock timestamps | QPC: the frame sampler's first tick, and each packet's QPC time (gaps filled with silence) |
| Status / stop | `~/.local/state/nightcap-standin/status.json`; SIGTERM | `%LOCALAPPDATA%\nightcap-standin\status.json`; create `stop` next to it |

At stop, each Track is shifted onto the video's clock (`adelay` or `atrim`, to the sample), padded or cut to the video's length, mixed into the Mix (`amix`, no normalising), and FFmpeg's dash muxer writes the six streams under Steam's names in 3 s chunks, plus `nightcap.json`. The stand-in's scratch folder (`~/.cache/nightcap-standin/`, `%LOCALAPPDATA%\nightcap-standin\`) keeps the raw captures, the logs and `mux.json` (the clocks and the offsets applied).

## Getting it

`nightcap_e2e.standin` builds or fetches every piece into `$NC_E2E_ROOT/cache` (pinned by sha256), never installing anything on the host:

- obs-vkcapture 1.5.6 (64 and 32 bit) from CachyOS's packages, with our own manifests: always loaded (no `enable_environment`) and kept out by `NIGHTCAP_DISABLE=1`, like Nightcap's layer. CachyOS mirrors drop old builds; when the URL is gone, pin the current build in `standin.py`.
- `vkrecv` from `linux/vkrecv.c` (needs `/opt/cuda/include`, FFmpeg, EGL and GL headers).
- `nightcap-standin.exe` (`cargo build -p nightcap-standin --target x86_64-pc-windows-gnu`) and `wasrec.exe` from `windows/wasrec.cpp` (mingw g++).
- FFmpeg 9.1 for Windows (gyan.dev's essentials build).

## Breaking it on purpose

`NIGHTCAP_STANDIN_BREAK` (from `e2e/run --break`) proves the checks catch a bad recorder:

- `drop-track:<game|mic|voice|other>`: that Track is recorded silent. Fails `audio.tracks` and `audio.mix`.
- `drop-frames`: 1 s of video is dropped at 75 % of the expected length (`NIGHTCAP_STANDIN_EXPECT`). Fails `video.gaps`.
