# fakeapp: the synthetic test game

One Rust program that pretends to be a game, a voice-chat app, a music player or a microphone, so the e2e checks can tell from footage alone whether Nightcap recorded the right things. Built from "Build fakeapp, the synthetic test game" (nicojeske/nightcap#18). It isn't part of Nightcap: nothing in Nightcap knows it exists.

```
fakeapp [--role game|voice|other|mic] [--duration S] [--size WxH] [--fps N] [--frame-log F.csv]
        [--hdr] [--patches] [--noise]
        [--name NAME | --keep-name] [--stream-name S] [--device D] [--title T] [--no-audio] [--backend vulkan|dx12|gl]
fakeapp contract                                        # print contract.json
fakeapp frame --frame N [--time-ms T] [--size WxH] --out f.pgm   # one game frame, drawn on the CPU
fakeapp tone --role R --seconds S --out f.wav           # a role's tone from t = 0 (feeds a virtual mic)
fakeapp play --file f.wav [--device NAME]                # a 48 kHz stereo 16-bit WAV, once (speech for the mic)
```

The `audio` feature (on by default) plays the tones. `--no-default-features` builds a fakeapp that only draws and needs no PulseAudio library, for the 32-bit Game (`--target i686-unknown-linux-gnu`); it runs with `--no-audio` only.

Build with `cargo build --release -p fakeapp` (Linux) or `--target x86_64-pc-windows-gnu` (Windows, cross-built with mingw). From Python, `nightcap_e2e.fakeapp.build(target)` does it.

## The roles

| Role | Process name | Plays | Draws |
|---|---|---|---|
| `game` | `fakegame` | 600 Hz | its window, the frame code |
| `voice` | `Discord` | 1000 Hz | nothing |
| `other` | `fakemusic` | 1500 Hz | nothing |
| `mic` | `fakemic` | 2200 Hz | nothing |

**Process name.** Nightcap and PipeWire know an app by its executable's name (PipeWire's `application.process.binary` sits on the client and comes from the executable, not from anything the app sets), so `--role` alone can't make a process look like Discord. Unless the binary is already called that, fakeapp makes a hard link (or a copy, across file systems) of itself under the role's name in `$TMPDIR/fakeapp-names/` and runs that. On Linux it `exec`s it, keeping the pid. On Windows it runs it as a child and waits, so `fakeapp.exe` stays the parent of `Discord.exe`, and a process-tree capture of either finds the sound. `--name` picks another name, `--keep-name` keeps the current one.

**Audio.** The normal APIs, as the real apps use them: PulseAudio's simple API on Linux (pipewire-pulse, like Discord), WASAPI shared mode on Windows. `--stream-name` sets the PulseAudio `media.name` or the WASAPI session's display name. `--device` picks the output: a PulseAudio sink name, or part of a WASAPI endpoint's name (`--role mic --device "CABLE Input"` plays into VB-CABLE, so "CABLE Output" carries the mic tone in the VM). On Linux, PipeWire won't link a playback stream into a source, so the harness feeds `nc-mic` from a `fakeapp tone` WAV with `pw-play -P '{ node.autoconnect=false }'` and `pw-link`.

**The game window** is drawn with wgpu: Vulkan on Linux, so Nightcap's implicit layer (and the stand-in layer) sees every present; DX12 on Windows, which in the GPU-less VM is WARP ("Microsoft Basic Render Driver"). It's borderless, exactly `--size` (default 2560×1440), and the frames are paced to `--fps` (default 240; `0` is as fast as it goes) with Immediate presentation where the surface offers it. If it falls behind, it doesn't burst to catch up. In the Windows VM, run it at 30 fps: the VM's compositor tops out at about 43.

**`--frame-log`** writes one CSV row per presented frame: `frame,t_us,work_us`. `t_us` is the render start since T0. `work_us` is the time from there until present returns, which is where a capture layer adds its cost: compare a run with the layer against one with `NIGHTCAP_DISABLE=1`.

**What else the window can do**, for the checks of which window Nightcap records: `--windowed` (title bar and borders), `--helper S` (a 200x150 window first, the game window S s later), `--launcher S` (a 960x540 window that after S s starts the game as a child, with the same other arguments, and stays until it ends), `--minimize-at S [--minimize-for S]` (minimized, drawing nothing), `--resize-at S --resize-to WxH` (another size from then on), `--drop-window-at S` (the window closes, the process goes on) and `--no-picture S` (nothing to record for S s: on Linux a window nothing is presented to with Vulkan, so no Vulkan layer sees it (fakeapp takes X11 for this), then a new one that is; on Windows the frames are black).

**HDR mode.** `--hdr` presents an HDR10 (BT.2020 PQ) surface: the frame code's white is at 203 nits, and the contract's colour patches (which `--patches` draws in SDR too) include highlights up to 1000 nits. The NVIDIA driver offers it in the isolated session; the Windows VM's WARP can't. **`--noise`** draws a strip of random grey that changes every frame, so that footage of it fills any bit rate.

**Stopping.** After `--duration`, on SIGINT/SIGTERM/Ctrl-C, or when the window closes. Under the fake Steam's reaper every descendant has to exit before the "game" ends, and fakeapp leaves none behind.

## The contract

[`contract.json`](contract.json) is the source of truth: fakeapp compiles it in, and `nightcap_e2e.fakeapp` reads the same file. T0 is the moment the role starts; every role keeps its own.

**Tones.** Each role's sine (amplitude 0.25, 48 kHz stereo) is on while `(t − offset) mod 1000 ms < 250 ms`, with 5 ms raised-cosine ramps inside the on time. The offsets (game 0, voice 250, other 500, mic 750 ms) tile the second, so a Mix of all four holds exactly one tone at a time. The tones are 400 Hz or more apart, at multiples of 100 Hz, so a 10 ms average after demodulating one nulls the others. The tone is locked to the clock, not to the stream: fakeapp writes 10 ms of silence, asks the API how long until it's heard, and from then on gives sample n the pattern at the time it will be heard. So the game's tone and its flash cell go on together, give or take the latency the API under-reports. If the stream underruns (a starved host or VM), the samples after it would be heard late (one stall shifted the sound by over half a second for the rest of a run). So every 100 ms fakeapp checks when its last queued sample will be heard, and once every reading of the last 2 s is off the same way it moves back in line by the smallest of them: late, it skips ahead (the pulse in flight is cut); early, it pauses. The readings swing by tens of ms for seconds after an underrun, so fewer of them say nothing. Off is 15 ms on Linux and 150 ms on Windows, where the VM's buffer padding jitters by tens of ms.

**Frame code.** The frame is a grid of 32×18 cells, in grey only (chroma subsampling and scaling don't matter):

- **Row 0, calibration:** even columns white, odd ones black. The decoder's threshold is the midpoint of their means, sampled over each cell's middle half.
- **Rows 1–2, payload:** 64 bits, row 1 then row 2, left to right, most significant bit first, white = 1. Frame number (32 bits: frames presented since start, the first is 0), render time in ms mod 2²⁴ (24 bits), and CRC-8 (polynomial 0x07, init 0, no reflection) over the 7 bytes before it. A repeated frame shows the same number again, a dropped one is skipped, and a torn or blended frame fails the CRC.
- **Cells (0..4, 4..8), flash:** white while the game tone is on at the frame's render time (ramps ignored). Comparing its edges with the Game track's onsets measures A/V sync.
- **Row 17, sweep:** one white cell at column `frame mod 32`. It's for human eyes, as are the seven-segment render time (`HH:MM:SS.mmm`) and frame number in the middle.

## Decoding (`nightcap_e2e.fakeapp`)

- `decode_frame(gray)` → `FrameCode(frame, time_ms, flash)` or `None`; `decode_video(path)` for a whole file through ffmpeg; `frame_run(codes)` counts decoded, undecodable, repeated, skipped and backwards frames.
- `read_wav(path)` / `read_audio(path)` (any track ffmpeg reads) → mono samples; `tones(x, rate)` → per role found: its level, the onsets of whole pulses, the phase (where the role's t = 0 falls in the track), intervals more than 2 ms off the period, and pulses cut short. A tone counts as present above 0.01 and above a tenth of the loudest one: a loud tone's pulse edges leak a little into the other bands, while a real leak between Tracks is as loud as the tone.

## Checks

- `cargo test -p fakeapp`: the payload, the CRC, the tone tiling, and frames decoding at several sizes.
- `uv run pytest tests/test_fakeapp.py` (in `e2e/`): what `fakeapp frame` and `fakeapp tone` produce decodes in Python, after scaling plus 2 Mbit/s x264, and after AAC. It also checks that a 100 ms gap in the audio shows.
- `uv run pytest tests/test_fakeapp_live.py` (marker `session`): a fake Steam launch through pressure-vessel in the isolated session, video through the stand-in layer and `vkrecv` (NVENC), each app's stream, the mic and the Mix through PipeWire. Every captured frame decodes, and each capture holds its own tone and no other. The stand-in's pieces are fetched and built into the cache on first use (`nightcap_e2e.standin`).
- **Windows:** `e2e/run windows` covers it (the stand-in's WGC capture and process loopback). Before that, by hand (2026-12-20, golden image of that day): a fake Steam launch of the game role at 1280×720 / 30 fps, plus the voice, other and mic roles, captured for 10 s with the spike's `wgcprobe` (changed to dump every frame) and `wasprobe` process loopback. All 246 captured frames decoded. The game drew 29.7 fps, and the capture skipped 54 frames under host load, which the frame numbers show as such. `fakegame`, `Discord` and `fakemusic` each held only their own tone. The `CABLE Output` recording held the mic tone. A system loopback held all four, the mic included, because process loopback follows the process to every endpoint, VB-CABLE's input too.
